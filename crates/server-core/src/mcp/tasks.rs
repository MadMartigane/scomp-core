//! In-memory registry for async MCP tasks (`task_create`, `task_get`, `task_cancel`, `task_list`).

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rmcp::schemars;
use scomp_storage::{MAX_TTL_SECS, random_hex};
use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::config::TasksConfig;

const TASK_ID_BYTES: usize = 16;
const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
const SECONDS_PER_DAY: u64 = 86_400;
const MAX_TASK_TTL: Duration = Duration::from_secs(MAX_TTL_SECS);
const DEFAULT_MAX_ACTIVE_TASKS: usize = 128;
const DEFAULT_MAX_RETAINED_TERMINAL_TASKS: usize = 512;
const DEFAULT_MAX_LIST_TASKS: usize = 100;

/// Lifecycle state of an async MCP task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(rename_all = "snake_case")]
pub(crate) enum TaskStatus {
    Working,
    Completed,
    Failed,
    Cancelled,
}

impl TaskStatus {
    /// Returns `true` when the task will no longer transition to another state.
    pub(crate) fn is_terminal(self) -> bool {
        !matches!(self, Self::Working)
    }
}

/// Immediate response returned by `task_create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub(crate) struct TaskCreated {
    pub task_id: String,
    pub kind: String,
    pub status: TaskStatus,
    pub status_message: String,
    pub poll_interval_ms: u64,
}

/// Detailed task view returned by `task_get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub(crate) struct TaskSnapshot {
    pub task_id: String,
    pub kind: String,
    pub status: TaskStatus,
    pub status_message: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Compact task entry returned by `task_list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub(crate) struct TaskSummary {
    pub task_id: String,
    pub kind: String,
    pub status: TaskStatus,
    pub status_message: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
}

/// Response returned by `task_cancel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub(crate) struct TaskCancelled {
    pub task_id: String,
    pub status: TaskStatus,
}

struct TaskEntry {
    seq: u64,
    task_id: String,
    kind: String,
    status: TaskStatus,
    status_message: String,
    created_at: String,
    updated_at: String,
    conversation_id: Option<String>,
    answer: Option<String>,
    error: Option<String>,
    ttl: Duration,
    expires_at: Option<Instant>,
    cancel: CancellationToken,
}

impl TaskEntry {
    fn snapshot(&self) -> TaskSnapshot {
        TaskSnapshot {
            task_id: self.task_id.clone(),
            kind: self.kind.clone(),
            status: self.status,
            status_message: self.status_message.clone(),
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
            conversation_id: self.conversation_id.clone(),
            answer: self.answer.clone(),
            error: self.error.clone(),
        }
    }

    fn summary(&self) -> TaskSummary {
        TaskSummary {
            task_id: self.task_id.clone(),
            kind: self.kind.clone(),
            status: self.status,
            status_message: self.status_message.clone(),
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
            conversation_id: self.conversation_id.clone(),
        }
    }

    fn transition_terminal(&mut self, status: TaskStatus, message: &str, now: Instant) -> bool {
        if self.status.is_terminal() {
            return false;
        }
        self.status = status;
        self.status_message = message.to_owned();
        self.updated_at = format_utc_iso8601(SystemTime::now());
        let capped_ttl = self.ttl.min(MAX_TASK_TTL);
        self.expires_at = Some(now.checked_add(capped_ttl).unwrap_or(now));
        true
    }

    fn transition_terminal_counted(
        &mut self,
        active: &AtomicU64,
        status: TaskStatus,
        message: &str,
        now: Instant,
    ) -> bool {
        if self.transition_terminal(status, message, now) {
            active.fetch_sub(1, Ordering::Relaxed);
            true
        } else {
            false
        }
    }
}

#[derive(Default)]
struct Inner {
    seq: u64,
    tasks: HashMap<String, TaskEntry>,
    handles: HashMap<String, JoinHandle<()>>,
}

/// Ephemeral in-memory registry tracking active and recently finished async MCP tasks.
#[derive(Clone)]
pub(crate) struct TaskRegistry {
    inner: Arc<Mutex<Inner>>,
    active: Arc<AtomicU64>,
    default_ttl: Duration,
    poll_interval_ms: u64,
    shutdown_timeout: Duration,
    max_active_tasks: usize,
    max_retained_terminal_tasks: usize,
    max_list_tasks: usize,
}

/// Handle passed into a spawned task future to report progress and terminal state.
#[derive(Clone)]
pub(crate) struct TaskHandle {
    task_id: String,
    inner: Arc<Mutex<Inner>>,
    active: Arc<AtomicU64>,
}

struct HandleGuard {
    task_id: String,
    inner: Arc<Mutex<Inner>>,
    active: Arc<AtomicU64>,
}

impl Drop for HandleGuard {
    fn drop(&mut self) {
        let now = Instant::now();
        let mut inner = lock_inner(&self.inner);
        inner.handles.remove(&self.task_id);
        if let Some(entry) = inner.tasks.get_mut(&self.task_id)
            && entry.transition_terminal_counted(&self.active, TaskStatus::Failed, "failed", now)
        {
            entry.error = Some("task terminated unexpectedly".to_owned());
        }
    }
}

fn lock_inner(inner: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn prune_expired(inner: &mut Inner, now: Instant) {
    inner.tasks.retain(|_, entry| {
        !entry.status.is_terminal() || entry.expires_at.is_some_and(|exp| exp > now)
    });
}

fn evict_excess_terminal(inner: &mut Inner, max_retained: usize) {
    let mut terminal: Vec<(u64, String)> = inner
        .tasks
        .values()
        .filter(|entry| entry.status.is_terminal())
        .map(|entry| (entry.seq, entry.task_id.clone()))
        .collect();
    if terminal.len() <= max_retained {
        return;
    }
    terminal.sort_by_key(|(seq, _)| *seq);
    let to_remove = terminal.len() - max_retained;
    for (_, task_id) in terminal.into_iter().take(to_remove) {
        inner.tasks.remove(&task_id);
    }
}

fn validate_task_id(task_id: &str) -> Result<(), String> {
    if task_id.trim().is_empty() {
        return Err("task_id must not be empty".to_owned());
    }
    Ok(())
}

/// Converts days since the Unix epoch (1970-01-01) to a proleptic Gregorian `(year, month, day)`.
///
/// Uses Howard Hinnant's `civil_from_days` algorithm.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}

/// Formats `time` as an RFC 3339 / ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SS.fffZ`).
pub(crate) fn format_utc_iso8601(time: SystemTime) -> String {
    let (days, secs_of_day, millis) = match time.duration_since(UNIX_EPOCH) {
        Ok(dur) => {
            let total_secs = dur.as_secs();
            let days = i64::try_from(total_secs / SECONDS_PER_DAY).unwrap_or(i64::MAX);
            (days, total_secs % SECONDS_PER_DAY, dur.subsec_millis())
        }
        Err(err) => {
            let dur = err.duration();
            let total_secs = dur.as_secs();
            let subsec_nanos = dur.subsec_nanos();
            let adjusted_secs = total_secs + u64::from(subsec_nanos > 0);
            let days = -i64::try_from(adjusted_secs.div_ceil(SECONDS_PER_DAY)).unwrap_or(i64::MAX);
            let rem = adjusted_secs % SECONDS_PER_DAY;
            let secs_of_day = if rem == 0 { 0 } else { SECONDS_PER_DAY - rem };
            let millis = if subsec_nanos == 0 {
                0
            } else {
                (1_000_000_000 - subsec_nanos) / 1_000_000
            };
            (days, secs_of_day, millis)
        }
    };
    let (year, month, day) = civil_from_days(days);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

impl TaskHandle {
    /// Returns `true` when the task has been cancelled or removed.
    pub(crate) fn is_cancelled(&self) -> bool {
        let inner = lock_inner(&self.inner);
        inner.tasks.get(&self.task_id).is_none_or(|entry| {
            entry.cancel.is_cancelled() || entry.status == TaskStatus::Cancelled
        })
    }

    /// Updates `status_message` while the task is still `Working`.
    pub(crate) fn set_status_message(&self, message: impl Into<String>) {
        let mut inner = lock_inner(&self.inner);
        if let Some(entry) = inner.tasks.get_mut(&self.task_id)
            && !entry.status.is_terminal()
        {
            entry.status_message = message.into();
            entry.updated_at = format_utc_iso8601(SystemTime::now());
        }
    }

    /// Marks the task `Completed` with its final answer and conversation ID if still `Working`.
    /// Returns `true` if this call performed the transition to `Completed`.
    pub(crate) fn complete(&self, conversation_id: String, answer: String) -> bool {
        let now = Instant::now();
        let mut inner = lock_inner(&self.inner);
        if let Some(entry) = inner.tasks.get_mut(&self.task_id)
            && entry.transition_terminal_counted(
                &self.active,
                TaskStatus::Completed,
                "completed",
                now,
            )
        {
            entry.conversation_id = Some(conversation_id);
            entry.answer = Some(answer);
            return true;
        }
        false
    }

    /// Marks the task `Failed` with an error message if still `Working`.
    pub(crate) fn fail(&self, error: String) {
        let now = Instant::now();
        let mut inner = lock_inner(&self.inner);
        if let Some(entry) = inner.tasks.get_mut(&self.task_id)
            && entry.transition_terminal_counted(&self.active, TaskStatus::Failed, "failed", now)
        {
            entry.error = Some(error);
        }
    }

    /// Marks the task `Cancelled` if still `Working`.
    pub(crate) fn mark_cancelled(&self) {
        let now = Instant::now();
        let mut inner = lock_inner(&self.inner);
        if let Some(entry) = inner.tasks.get_mut(&self.task_id) {
            entry.transition_terminal_counted(
                &self.active,
                TaskStatus::Cancelled,
                "cancelled",
                now,
            );
        }
    }
}

impl TaskRegistry {
    /// Creates an empty registry using `effective_turn_cap_secs + tasks_config.retention_margin_secs`
    /// as the default terminal retention TTL. The argument is the effective
    /// absolute turn cap (never the idle timeout) of the active harness.
    pub(crate) fn new(effective_turn_cap_secs: u64, tasks_config: &TasksConfig) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner::default())),
            active: Arc::new(AtomicU64::new(0)),
            default_ttl: Duration::from_secs(
                effective_turn_cap_secs.saturating_add(tasks_config.retention_margin_secs),
            )
            .min(MAX_TASK_TTL),
            poll_interval_ms: tasks_config.poll_interval_ms,
            shutdown_timeout: DEFAULT_SHUTDOWN_TIMEOUT,
            max_active_tasks: DEFAULT_MAX_ACTIVE_TASKS,
            max_retained_terminal_tasks: DEFAULT_MAX_RETAINED_TERMINAL_TASKS,
            max_list_tasks: DEFAULT_MAX_LIST_TASKS,
        }
    }

    /// Returns a shared handle to the exact count of `Working` (active) tasks.
    ///
    /// The counter is incremented when `spawn` inserts a `Working` entry and decremented
    /// exactly once when that entry transitions to a terminal status.
    pub(crate) fn active_count_handle(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.active)
    }

    /// Resolves the terminal retention TTL for a task type override or the registry default.
    pub(crate) fn effective_ttl(&self, task_type_ttl_secs: Option<u64>) -> Duration {
        task_type_ttl_secs
            .map_or(self.default_ttl, Duration::from_secs)
            .min(MAX_TASK_TTL)
    }

    #[cfg(test)]
    pub(crate) async fn wait_for_task(&self, task_id: &str) {
        let handle = lock_inner(&self.inner).handles.remove(task_id);
        if let Some(handle) = handle {
            let _ = handle.await;
        }
    }

    /// Registers a new `Working` task and spawns `runner` on the current Tokio runtime.
    pub(crate) fn spawn<F, Fut>(
        &self,
        kind: String,
        conversation_id: Option<String>,
        ttl: Duration,
        runner: F,
    ) -> Result<TaskCreated, String>
    where
        F: FnOnce(TaskHandle) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let task_id =
            random_hex(TASK_ID_BYTES).map_err(|error| format!("storage error: {error}"))?;
        let timestamp = format_utc_iso8601(SystemTime::now());
        let cancel = CancellationToken::new();
        let handle = TaskHandle {
            task_id: task_id.clone(),
            inner: Arc::clone(&self.inner),
            active: Arc::clone(&self.active),
        };
        let guard = HandleGuard {
            task_id: task_id.clone(),
            inner: Arc::clone(&self.inner),
            active: Arc::clone(&self.active),
        };
        let task_cancel = cancel.clone();

        {
            let mut inner = lock_inner(&self.inner);
            prune_expired(&mut inner, Instant::now());
            evict_excess_terminal(&mut inner, self.max_retained_terminal_tasks);
            let active_count = inner
                .tasks
                .values()
                .filter(|entry| !entry.status.is_terminal())
                .count();
            if active_count >= self.max_active_tasks {
                return Err(format!(
                    "maximum active tasks limit reached ({})",
                    self.max_active_tasks
                ));
            }
            inner.seq += 1;
            let seq = inner.seq;
            inner.tasks.insert(
                task_id.clone(),
                TaskEntry {
                    seq,
                    task_id: task_id.clone(),
                    kind: kind.clone(),
                    status: TaskStatus::Working,
                    status_message: "starting".to_owned(),
                    created_at: timestamp.clone(),
                    updated_at: timestamp,
                    conversation_id,
                    answer: None,
                    error: None,
                    ttl: ttl.min(MAX_TASK_TTL),
                    expires_at: None,
                    cancel,
                },
            );
            self.active.fetch_add(1, Ordering::Relaxed);
            let spawned = tokio::spawn(async move {
                let _guard = guard;
                tokio::select! {
                    biased;
                    () = task_cancel.cancelled() => {
                        handle.mark_cancelled();
                    }
                    () = runner(handle.clone()) => {}
                }
            });
            inner.handles.insert(task_id.clone(), spawned);
        }

        Ok(TaskCreated {
            task_id,
            kind,
            status: TaskStatus::Working,
            status_message: "starting".to_owned(),
            poll_interval_ms: self.poll_interval_ms,
        })
    }

    /// Returns the current snapshot of `task_id` after pruning expired entries.
    pub(crate) fn get(&self, task_id: &str) -> Result<TaskSnapshot, String> {
        validate_task_id(task_id)?;
        let mut inner = lock_inner(&self.inner);
        prune_expired(&mut inner, Instant::now());
        inner
            .tasks
            .get(task_id)
            .map(TaskEntry::snapshot)
            .ok_or_else(|| format!("unknown task_id: {task_id}"))
    }

    /// Cancels `task_id` if `Working`, or returns its existing terminal status idempotently.
    pub(crate) fn cancel(&self, task_id: &str) -> Result<TaskCancelled, String> {
        validate_task_id(task_id)?;
        let now = Instant::now();
        let (token, status) = {
            let mut inner = lock_inner(&self.inner);
            prune_expired(&mut inner, now);
            let entry = inner
                .tasks
                .get_mut(task_id)
                .ok_or_else(|| format!("unknown task_id: {task_id}"))?;
            let result = if entry.status.is_terminal() {
                (None, entry.status)
            } else {
                entry.transition_terminal_counted(
                    &self.active,
                    TaskStatus::Cancelled,
                    "cancelled",
                    now,
                );
                (Some(entry.cancel.clone()), TaskStatus::Cancelled)
            };
            evict_excess_terminal(&mut inner, self.max_retained_terminal_tasks);
            result
        };
        if let Some(cancel) = token {
            cancel.cancel();
        }
        Ok(TaskCancelled {
            task_id: task_id.to_owned(),
            status,
        })
    }

    /// Lists all active and retained terminal tasks ordered newest first.
    pub(crate) fn list(&self) -> Vec<TaskSummary> {
        let mut inner = lock_inner(&self.inner);
        prune_expired(&mut inner, Instant::now());
        evict_excess_terminal(&mut inner, self.max_retained_terminal_tasks);
        let mut entries: Vec<&TaskEntry> = inner.tasks.values().collect();
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.seq));
        entries.truncate(self.max_list_tasks);
        entries.into_iter().map(TaskEntry::summary).collect()
    }

    /// Cancels all active tasks and awaits their join handles up to `shutdown_timeout`.
    pub(crate) async fn shutdown(&self) {
        let now = Instant::now();
        let (tokens, handles) = {
            let mut inner = lock_inner(&self.inner);
            let tokens: Vec<CancellationToken> = inner
                .tasks
                .values_mut()
                .filter_map(|entry| {
                    if entry.transition_terminal_counted(
                        &self.active,
                        TaskStatus::Cancelled,
                        "cancelled",
                        now,
                    ) {
                        Some(entry.cancel.clone())
                    } else {
                        None
                    }
                })
                .collect();
            let handles: Vec<(String, JoinHandle<()>)> = inner.handles.drain().collect();
            (tokens, handles)
        };

        for token in tokens {
            token.cancel();
        }

        let deadline = tokio::time::Instant::now() + self.shutdown_timeout;
        for (task_id, handle) in handles {
            match tokio::time::timeout_at(deadline, handle).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    tracing::warn!(%task_id, %error, "task panicked during shutdown");
                }
                Err(_) => {
                    tracing::warn!(%task_id, "task did not finish before shutdown timeout");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::Notify;

    fn test_registry(default_ttl_secs: u64) -> TaskRegistry {
        TaskRegistry::new(
            default_ttl_secs,
            &TasksConfig {
                retention_margin_secs: 0,
                poll_interval_ms: 50,
            },
        )
    }

    #[test]
    fn format_utc_iso8601_known_dates() {
        assert_eq!(format_utc_iso8601(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        let leap = UNIX_EPOCH + Duration::from_secs(951_782_400) + Duration::from_millis(123);
        assert_eq!(format_utc_iso8601(leap), "2000-02-29T00:00:00.123Z");
        let y2024 = UNIX_EPOCH + Duration::from_secs(1_709_251_199) + Duration::from_millis(999);
        assert_eq!(format_utc_iso8601(y2024), "2024-02-29T23:59:59.999Z");
        let pre_epoch = UNIX_EPOCH - Duration::from_millis(1);
        assert_eq!(format_utc_iso8601(pre_epoch), "1969-12-31T23:59:59.999Z");
    }

    #[tokio::test]
    async fn spawn_progress_complete_and_list_order() -> Result<(), String> {
        let registry = test_registry(60);
        let first = registry.spawn(
            "ask".to_owned(),
            None,
            registry.effective_ttl(None),
            |handle| async move {
                handle.set_status_message("thinking");
                handle.complete("conv-1".to_owned(), "answer-1".to_owned());
            },
        )?;
        assert_eq!(first.task_id.len(), 32);
        assert_eq!(first.status, TaskStatus::Working);
        assert_eq!(first.poll_interval_ms, 50);

        let second = registry.spawn(
            "clarify".to_owned(),
            Some("conv-2".to_owned()),
            registry.effective_ttl(Some(120)),
            |handle| async move {
                handle.complete("conv-2".to_owned(), "answer-2".to_owned());
            },
        )?;

        registry.wait_for_task(&first.task_id).await;
        registry.wait_for_task(&second.task_id).await;

        let snap = registry.get(&first.task_id)?;
        assert_eq!(snap.status, TaskStatus::Completed);
        assert_eq!(snap.status_message, "completed");
        assert_eq!(snap.conversation_id.as_deref(), Some("conv-1"));
        assert_eq!(snap.answer.as_deref(), Some("answer-1"));
        assert_eq!(snap.error, None);

        let list = registry.list();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].task_id, second.task_id);
        assert_eq!(list[1].task_id, first.task_id);
        Ok(())
    }

    #[tokio::test]
    async fn fail_preserves_error_and_omits_answer() -> Result<(), String> {
        let registry = test_registry(60);
        let created = registry.spawn(
            "ask".to_owned(),
            None,
            Duration::from_secs(60),
            |handle| async move {
                handle.fail("boom".to_owned());
            },
        )?;
        registry.wait_for_task(&created.task_id).await;

        let snap = registry.get(&created.task_id)?;
        assert_eq!(snap.status, TaskStatus::Failed);
        assert_eq!(snap.status_message, "failed");
        assert_eq!(snap.answer, None);
        assert_eq!(snap.error.as_deref(), Some("boom"));
        Ok(())
    }

    #[tokio::test]
    async fn cancel_stops_active_task_and_is_idempotent() -> Result<(), String> {
        let registry = test_registry(60);
        let dropped = Arc::new(AtomicBool::new(false));
        let dropped_flag = Arc::clone(&dropped);
        let started = Arc::new(Notify::new());
        let started_wait = Arc::clone(&started);

        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let created = registry.spawn(
            "ship".to_owned(),
            None,
            Duration::from_secs(60),
            move |handle| async move {
                let _flag = DropFlag(dropped_flag);
                started.notify_one();
                std::future::pending::<()>().await;
                handle.complete("late".to_owned(), "should not win".to_owned());
            },
        )?;
        started_wait.notified().await;

        let first_cancel = registry.cancel(&created.task_id)?;
        assert_eq!(first_cancel.status, TaskStatus::Cancelled);

        registry.wait_for_task(&created.task_id).await;
        assert!(dropped.load(Ordering::SeqCst));

        let snap = registry.get(&created.task_id)?;
        assert_eq!(snap.status, TaskStatus::Cancelled);
        assert_eq!(snap.answer, None);

        let repeat = registry.cancel(&created.task_id)?;
        assert_eq!(repeat.status, TaskStatus::Cancelled);
        Ok(())
    }

    #[tokio::test]
    async fn ttl_expiry_prunes_terminal_tasks_only() -> Result<(), String> {
        let registry = test_registry(60);
        let short = registry.spawn(
            "ask".to_owned(),
            None,
            Duration::from_millis(30),
            |handle| async move {
                handle.complete("conv-short".to_owned(), "done".to_owned());
            },
        )?;
        let active = registry.spawn(
            "ask".to_owned(),
            None,
            Duration::from_millis(30),
            |_handle| async move {
                std::future::pending::<()>().await;
            },
        )?;

        registry.wait_for_task(&short.task_id).await;
        // Advance past the 30ms TTL deterministically using an injected Instant.
        let after_ttl = Instant::now() + Duration::from_secs(1);
        {
            let mut inner = lock_inner(&registry.inner);
            prune_expired(&mut inner, after_ttl);
            assert!(!inner.tasks.contains_key(&short.task_id));
            assert!(inner.tasks.contains_key(&active.task_id));
        }

        let err = registry.get(&short.task_id);
        assert!(err.is_err());
        let list = registry.list();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].task_id, active.task_id);

        registry.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn shutdown_cancels_and_drains_running_tasks() -> Result<(), String> {
        let registry = test_registry(60);
        let finished = Arc::new(AtomicBool::new(false));
        let finished_flag = Arc::clone(&finished);
        let started = Arc::new(Notify::new());
        let started_wait = Arc::clone(&started);

        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let created = registry.spawn(
            "ask".to_owned(),
            None,
            Duration::from_secs(60),
            move |_handle| async move {
                let _flag = DropFlag(finished_flag);
                started.notify_one();
                std::future::pending::<()>().await;
            },
        )?;
        started_wait.notified().await;

        registry.shutdown().await;
        assert!(finished.load(Ordering::SeqCst));
        assert_eq!(
            registry.get(&created.task_id)?.status,
            TaskStatus::Cancelled
        );
        Ok(())
    }

    #[test]
    fn blank_task_id_is_rejected() {
        let registry = test_registry(60);
        assert_eq!(
            registry.get("   ").err().as_deref(),
            Some("task_id must not be empty")
        );
        assert_eq!(
            registry.cancel("").err().as_deref(),
            Some("task_id must not be empty")
        );
    }

    #[test]
    fn unknown_non_empty_task_id_returns_error() {
        let registry = test_registry(60);
        assert_eq!(
            registry.get("nonexistent-id").err().as_deref(),
            Some("unknown task_id: nonexistent-id")
        );
        assert_eq!(
            registry.cancel("nonexistent-id").err().as_deref(),
            Some("unknown task_id: nonexistent-id")
        );
    }

    #[tokio::test]
    async fn cancel_on_terminal_returns_existing_status_and_handle_calls_are_noops()
    -> Result<(), String> {
        let registry = test_registry(60);
        let completed = registry.spawn(
            "ask".to_owned(),
            None,
            Duration::from_secs(60),
            |handle| async move {
                assert!(handle.complete("conv-1".to_owned(), "done".to_owned()));
                // Post-terminal Handle calls must be no-ops.
                handle.set_status_message("late");
                assert!(!handle.complete("conv-2".to_owned(), "overwrite".to_owned()));
                handle.fail("late error".to_owned());
                handle.mark_cancelled();
            },
        )?;
        registry.wait_for_task(&completed.task_id).await;
        assert_eq!(
            registry.cancel(&completed.task_id)?.status,
            TaskStatus::Completed
        );
        let snap = registry.get(&completed.task_id)?;
        assert_eq!(snap.status, TaskStatus::Completed);
        assert_eq!(snap.status_message, "completed");
        assert_eq!(snap.conversation_id.as_deref(), Some("conv-1"));
        assert_eq!(snap.answer.as_deref(), Some("done"));
        assert_eq!(snap.error, None);

        let failed = registry.spawn(
            "ask".to_owned(),
            None,
            Duration::from_secs(60),
            |handle| async move {
                handle.fail("boom".to_owned());
                handle.set_status_message("late");
                assert!(!handle.complete("conv-x".to_owned(), "nope".to_owned()));
                handle.mark_cancelled();
            },
        )?;
        registry.wait_for_task(&failed.task_id).await;
        assert_eq!(registry.cancel(&failed.task_id)?.status, TaskStatus::Failed);
        let snap = registry.get(&failed.task_id)?;
        assert_eq!(snap.status, TaskStatus::Failed);
        assert_eq!(snap.status_message, "failed");
        assert_eq!(snap.error.as_deref(), Some("boom"));
        Ok(())
    }

    #[tokio::test]
    async fn handle_guard_drop_marks_aborted_task_failed() -> Result<(), String> {
        let registry = test_registry(60);
        let created = registry.spawn(
            "ask".to_owned(),
            None,
            Duration::from_secs(60),
            |_handle| async move {
                // Return without calling complete/fail/mark_cancelled.
            },
        )?;
        registry.wait_for_task(&created.task_id).await;
        let snap = registry.get(&created.task_id)?;
        assert_eq!(snap.status, TaskStatus::Failed);
        assert_eq!(snap.error.as_deref(), Some("task terminated unexpectedly"));
        Ok(())
    }

    #[tokio::test]
    async fn registry_enforces_active_retained_and_list_caps() -> Result<(), String> {
        let mut registry = test_registry(60);
        registry.max_active_tasks = 2;
        registry.max_retained_terminal_tasks = 2;
        registry.max_list_tasks = 2;

        let a = registry.spawn("ask".to_owned(), None, Duration::from_secs(60), |_| async {
            std::future::pending::<()>().await;
        })?;
        let _b = registry.spawn("ask".to_owned(), None, Duration::from_secs(60), |_| async {
            std::future::pending::<()>().await;
        })?;
        assert!(
            registry
                .spawn("ask".to_owned(), None, Duration::from_secs(60), |_| async {
                })
                .is_err()
        );

        let _ = registry.cancel(&a.task_id)?;
        let c = registry.spawn(
            "ask".to_owned(),
            None,
            Duration::from_secs(60),
            |handle| async move {
                handle.complete("c".to_owned(), "ok".to_owned());
            },
        )?;
        registry.wait_for_task(&c.task_id).await;
        let d = registry.spawn(
            "ask".to_owned(),
            None,
            Duration::from_secs(60),
            |handle| async move {
                handle.complete("d".to_owned(), "ok".to_owned());
            },
        )?;
        registry.wait_for_task(&d.task_id).await;
        let list = registry.list();
        assert_eq!(list.len(), 2);
        assert!(registry.get(&a.task_id).is_err());

        registry.shutdown().await;
        Ok(())
    }

    #[test]
    fn active_counter_starts_at_zero() {
        let registry = test_registry(60);
        assert_eq!(registry.active.load(Ordering::Relaxed), 0);
        let handle = registry.active_count_handle();
        assert!(Arc::ptr_eq(&handle, &registry.active));
        assert_eq!(handle.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn active_counter_reads_one_while_parked_and_zero_after_complete() -> Result<(), String> {
        let registry = test_registry(60);
        let started = Arc::new(Notify::new());
        let started_wait = Arc::clone(&started);
        let release = Arc::new(Notify::new());
        let release_wait = Arc::clone(&release);

        let created = registry.spawn(
            "ask".to_owned(),
            None,
            Duration::from_secs(60),
            move |handle| async move {
                started.notify_one();
                release_wait.notified().await;
                assert!(handle.complete("conv-1".to_owned(), "answer-1".to_owned()));
                // Post-terminal calls are no-ops and must not touch the counter.
                handle.fail("late".to_owned());
                handle.mark_cancelled();
            },
        )?;
        started_wait.notified().await;
        assert_eq!(registry.active.load(Ordering::Relaxed), 1);

        release.notify_one();
        registry.wait_for_task(&created.task_id).await;
        // `complete` decremented 1 -> 0 exactly once; the post-terminal calls above and
        // the `HandleGuard` drop must not decrement again (a second decrement would
        // wrap the `u64` counter to `u64::MAX`).
        assert_eq!(registry.active.load(Ordering::Relaxed), 0);
        assert_eq!(
            registry.cancel(&created.task_id)?.status,
            TaskStatus::Completed
        );
        assert_eq!(registry.active.load(Ordering::Relaxed), 0);
        Ok(())
    }

    #[tokio::test]
    async fn active_counter_returns_to_zero_after_fail() -> Result<(), String> {
        let registry = test_registry(60);
        let started = Arc::new(Notify::new());
        let started_wait = Arc::clone(&started);
        let release = Arc::new(Notify::new());
        let release_wait = Arc::clone(&release);

        let created = registry.spawn(
            "ask".to_owned(),
            None,
            Duration::from_secs(60),
            move |handle| async move {
                started.notify_one();
                release_wait.notified().await;
                handle.fail("boom".to_owned());
            },
        )?;
        started_wait.notified().await;
        assert_eq!(registry.active.load(Ordering::Relaxed), 1);

        release.notify_one();
        registry.wait_for_task(&created.task_id).await;
        assert_eq!(registry.active.load(Ordering::Relaxed), 0);
        assert_eq!(registry.get(&created.task_id)?.status, TaskStatus::Failed);
        Ok(())
    }

    #[tokio::test]
    async fn active_counter_counts_parked_tasks_and_zeroes_after_cancel() -> Result<(), String> {
        let registry = test_registry(60);
        let started_a = Arc::new(Notify::new());
        let started_a_wait = Arc::clone(&started_a);
        let started_b = Arc::new(Notify::new());
        let started_b_wait = Arc::clone(&started_b);

        let a = registry.spawn(
            "ask".to_owned(),
            None,
            Duration::from_secs(60),
            move |_handle| async move {
                started_a.notify_one();
                std::future::pending::<()>().await;
            },
        )?;
        let b = registry.spawn(
            "ask".to_owned(),
            None,
            Duration::from_secs(60),
            move |_handle| async move {
                started_b.notify_one();
                std::future::pending::<()>().await;
            },
        )?;
        started_a_wait.notified().await;
        started_b_wait.notified().await;
        assert_eq!(registry.active.load(Ordering::Relaxed), 2);

        assert_eq!(registry.cancel(&a.task_id)?.status, TaskStatus::Cancelled);
        assert_eq!(registry.active.load(Ordering::Relaxed), 1);
        assert_eq!(registry.cancel(&b.task_id)?.status, TaskStatus::Cancelled);
        assert_eq!(registry.active.load(Ordering::Relaxed), 0);

        registry.wait_for_task(&a.task_id).await;
        registry.wait_for_task(&b.task_id).await;
        // The in-task cancellation path and the `HandleGuard` drops must not decrement
        // again: the counter stays exactly 0.
        assert_eq!(registry.active.load(Ordering::Relaxed), 0);
        Ok(())
    }

    #[tokio::test]
    async fn active_counter_returns_to_zero_after_shutdown() -> Result<(), String> {
        let registry = test_registry(60);
        let started = Arc::new(Notify::new());
        let started_wait = Arc::clone(&started);

        let created = registry.spawn(
            "ask".to_owned(),
            None,
            Duration::from_secs(60),
            move |_handle| async move {
                started.notify_one();
                std::future::pending::<()>().await;
            },
        )?;
        started_wait.notified().await;
        assert_eq!(registry.active.load(Ordering::Relaxed), 1);

        registry.shutdown().await;
        assert_eq!(registry.active.load(Ordering::Relaxed), 0);
        assert_eq!(
            registry.get(&created.task_id)?.status,
            TaskStatus::Cancelled
        );
        Ok(())
    }

    #[tokio::test]
    async fn active_counter_returns_to_zero_after_runner_abort() -> Result<(), String> {
        let registry = test_registry(60);
        let created = registry.spawn(
            "ask".to_owned(),
            None,
            Duration::from_secs(60),
            |_handle| async move {
                // Return without any terminal transition: the `HandleGuard` drop path
                // marks the task `Failed` and must decrement the counter exactly once.
            },
        )?;
        registry.wait_for_task(&created.task_id).await;
        assert_eq!(registry.active.load(Ordering::Relaxed), 0);
        let snap = registry.get(&created.task_id)?;
        assert_eq!(snap.status, TaskStatus::Failed);
        assert_eq!(snap.error.as_deref(), Some("task terminated unexpectedly"));
        Ok(())
    }
}
