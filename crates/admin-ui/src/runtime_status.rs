//! Admin UI "Runtime Status" section: a read-only view of the single instantiated
//! ACP harness plus the config-only state of the other configured harnesses.
//!
//! One `set_interval` (6 s) per dashboard mount polls the O(1)
//! `GET /api/runtime/status` endpoint and updates only existing text nodes — no
//! element creation, no table rebuild, no new listeners on a tick. The configured
//! table is rebuilt only from the owned row model pushed through the router
//! harnesses sync funnel (mount and explicit admin CRUD) — Runtime Status never
//! fetches the config itself. Background poll/reload failures write only the
//! section-local polite status banner, never the global `report`/`clear_error`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use serde_json::Value;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::spawn_local;
use web_sys::Element;

use crate::forms::{clear_status, set_status};
use crate::router::harnesses::{ConfiguredHarnessRow, HarnessesChangedFn};
use crate::{
    TableRow, append, call, element_with_class, error_message, fill_table, section, text_cell,
};

const POLL_INTERVAL_MS: i32 = 6000;
const STATUS_PATH: &str = "/api/runtime/status";
const ACTIVE_HEADERS: [&str; 2] = ["Field", "Value"];
const CONFIGURED_HEADERS: [&str; 5] = ["Name", "Command", "Model", "Enabled", "Runtime"];
const PLACEHOLDER: &str = "—";

const RUNTIME_RUNNING: &str = "running";
const RUNTIME_NOT_SPAWNED: &str = "not spawned";
const STATE_BUSY: &str = "busy";
const STATE_IDLE: &str = "idle";
const STATE_NONE: &str = "—";
const INACTIVE_LABEL: &str = "inactive (not instantiated)";
const ENABLED_LABEL: &str = "enabled";
const DISABLED_LABEL: &str = "disabled";

/// Panel-local DOM handles for the Runtime Status section.
#[derive(Clone)]
struct PanelHandles {
    name_cell: Element,
    runtime_cell: Element,
    state_cell: Element,
    active_turns_cell: Element,
    active_tasks_cell: Element,
    configured_table: Element,
    /// Harness name -> its Runtime cell, repopulated on every configured-table rebuild.
    configured_rows: Rc<RefCell<Vec<(String, Element)>>>,
    /// Section-local polite status banner for background poll/reload errors.
    status_banner: Element,
    in_flight: Rc<Cell<bool>>,
    /// Generation counter to discard stale `reload_configured` completions.
    reload_gen: Rc<Cell<u64>>,
}

/// The single 6 s polling interval owned by one dashboard mount: its browser
/// handle plus the closure registered on it. The closure holds this state
/// strongly, so the interval stays alive for exactly as long as it is ticking;
/// stopping it breaks that reference and releases the closure instead of
/// forgetting it. `PollInterval::stop` owns cleanup (not `Drop`) because the
/// closure holds a strong `Rc<PollInterval>` cycle so polling outlives the
/// dropped `RuntimeStatusView` handle.
#[derive(Default)]
struct PollInterval {
    handle: Cell<Option<i32>>,
    closure: RefCell<Option<Closure<dyn FnMut()>>>,
}

impl PollInterval {
    /// Stops the timer, if still registered.
    fn clear_timer(&self) {
        if let Some(handle) = self.handle.take()
            && let Some(window) = web_sys::window()
        {
            window.clear_interval_with_handle(handle);
        }
    }

    /// Stops the timer and releases the registered closure, breaking the interval's
    /// self-reference. The drop is deferred to a later microtask because this runs
    /// inside the closure's own tick, where freeing the running `FnMut` environment
    /// would be unsound.
    fn stop(&self) {
        self.clear_timer();
        if let Some(closure) = self.closure.borrow_mut().take() {
            spawn_local(async move { drop(closure) });
        }
    }
}

/// Mounted Runtime Status section handed to the dashboard: the tracked panel
/// handles plus the interval state that owns the polling closure.
#[derive(Clone)]
pub(crate) struct RuntimeStatusView {
    handles: PanelHandles,
    interval: Rc<PollInterval>,
}

/// Parsed snapshot of `GET /api/runtime/status`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RuntimeStatusSnapshot {
    harness_name: String,
    spawned: bool,
    active_turns: u64,
    active_tasks: u64,
}

/// Parses the `GET /api/runtime/status` reply into a snapshot. The harness name
/// is required; the counters default to `false`/`0` when absent.
fn parse_status_reply(body: &Value) -> Result<RuntimeStatusSnapshot, String> {
    let harness = &body["active_harness"];
    let harness_name = harness["name"]
        .as_str()
        .ok_or_else(|| "runtime status reply is missing active_harness.name".to_owned())?
        .to_owned();
    Ok(RuntimeStatusSnapshot {
        harness_name,
        spawned: harness["spawned"].as_bool().unwrap_or(false),
        active_turns: harness["active_turns"].as_u64().unwrap_or(0),
        active_tasks: body["active_tasks"].as_u64().unwrap_or(0),
    })
}

/// Runtime label: `"running"` while the harness process is alive **or** a turn is
/// active, `"not spawned"` otherwise. The `active_turns` term keeps the label
/// truthful during the transient first-spawn window, where `spawned` is not yet
/// mirrored while a turn is already active.
fn runtime_label(spawned: bool, active_turns: u64) -> &'static str {
    if spawned || active_turns > 0 {
        RUNTIME_RUNNING
    } else {
        RUNTIME_NOT_SPAWNED
    }
}

/// State label: `"busy"` while any turn is active (including the transient
/// first-spawn window), `"idle"` once spawned with no active turn, `"—"` otherwise.
fn state_label(spawned: bool, active_turns: u64) -> &'static str {
    if active_turns > 0 {
        STATE_BUSY
    } else if spawned {
        STATE_IDLE
    } else {
        STATE_NONE
    }
}

/// Enabled column label from config data.
fn enabled_label(enabled: bool) -> &'static str {
    if enabled {
        ENABLED_LABEL
    } else {
        DISABLED_LABEL
    }
}

/// Runtime label of a configured row: the live label when the row is the active
/// harness, `"inactive (not instantiated)"` for every other row (or when no
/// status snapshot is available).
fn configured_runtime_label(
    row_name: &str,
    snapshot: Option<&RuntimeStatusSnapshot>,
) -> &'static str {
    match snapshot {
        Some(snapshot) if snapshot.harness_name == row_name => {
            runtime_label(snapshot.spawned, snapshot.active_turns)
        }
        _ => INACTIVE_LABEL,
    }
}

impl RuntimeStatusView {
    /// Callback chained into the router harnesses sync funnel: receives the parsed
    /// configured rows on mount and after explicit admin CRUD (never on poll
    /// ticks), clones them into an owned Vec BEFORE `spawn_local`, and reloads the
    /// configured table from that owned snapshot.
    pub(crate) fn reload_callback(&self) -> HarnessesChangedFn {
        let handles = self.handles.clone();
        Rc::new(move |rows: &[ConfiguredHarnessRow]| {
            // Own the rows before spawning so the async block holds no borrow
            // across an await.
            let owned_rows: Vec<ConfiguredHarnessRow> = rows.to_vec();
            let handles = handles.clone();
            spawn_local(async move {
                reload_configured(&handles, owned_rows).await;
            });
        })
    }
}

impl PanelHandles {
    /// Whether every tracked cell is still attached to the document. Logout tears
    /// the dashboard DOM down, which disconnects the cells.
    fn tracked_connected(&self) -> bool {
        self.name_cell.is_connected()
            && self.runtime_cell.is_connected()
            && self.state_cell.is_connected()
            && self.active_turns_cell.is_connected()
            && self.active_tasks_cell.is_connected()
            && self.configured_table.is_connected()
    }
}

/// One poll tick: stops the interval when the dashboard was torn down or on
/// 401, skips while a fetch is in flight, and otherwise refreshes the existing
/// text nodes in place. Background failures write only the section-local polite
/// banner — never the global `report`/`clear_error` user-action messages.
fn poll_tick(handles: &PanelHandles, interval: &Rc<PollInterval>) {
    if !handles.tracked_connected() {
        interval.stop();
        return;
    }
    if handles.in_flight.get() {
        return;
    }
    handles.in_flight.set(true);
    let handles = handles.clone();
    let interval = Rc::clone(interval);
    spawn_local(async move {
        match fetch_status_snapshot().await {
            // 401: `call` already rendered the login view; stop polling silently.
            Ok(None) => interval.stop(),
            Err(error) => set_status(&handles.status_banner, &error_message(&error)),
            Ok(Some(snapshot)) => {
                apply_status(&handles, &snapshot);
                // Successful recovery clears only the section-local banner.
                clear_status(&handles.status_banner);
            }
        }
        handles.in_flight.set(false);
    });
}

/// Writes a parsed snapshot into existing text nodes only: the five active-block
/// value cells plus EVERY tracked configured row's Runtime cell via
/// `configured_runtime_label` (the matching row gets the live `runtime_label`,
/// all others `INACTIVE_LABEL`). No element creation, no table rebuild, no new
/// listeners.
fn apply_status(handles: &PanelHandles, snapshot: &RuntimeStatusSnapshot) {
    let active_turns = snapshot.active_turns.to_string();
    let active_tasks = snapshot.active_tasks.to_string();
    handles
        .name_cell
        .set_text_content(Some(&snapshot.harness_name));
    handles
        .runtime_cell
        .set_text_content(Some(runtime_label(snapshot.spawned, snapshot.active_turns)));
    handles
        .state_cell
        .set_text_content(Some(state_label(snapshot.spawned, snapshot.active_turns)));
    handles
        .active_turns_cell
        .set_text_content(Some(&active_turns));
    handles
        .active_tasks_cell
        .set_text_content(Some(&active_tasks));
    // Relabel EVERY tracked configured row from the canonical helper: the active
    // harness keeps its live label, all others get `INACTIVE_LABEL`. This also
    // prevents stale live labels if the active name ever changes without a rebuild.
    for (name, cell) in handles.configured_rows.borrow().iter() {
        cell.set_text_content(Some(configured_runtime_label(name, Some(snapshot))));
    }
}

/// Fetches one status snapshot; `Ok(None)` means 401 (login already rendered by
/// `call`), any other failure is an `Err`.
async fn fetch_status_snapshot() -> Result<Option<RuntimeStatusSnapshot>, JsValue> {
    let Some(reply) = call("GET", STATUS_PATH, None).await? else {
        return Ok(None);
    };
    parse_status_reply(&reply.body)
        .map(Some)
        .map_err(|message| JsValue::from_str(&message))
}

/// Rebuilds ONLY the configured table rows from the owned rows pushed through the
/// harnesses sync funnel plus a fresh `GET /api/runtime/status` snapshot. The same
/// snapshot is applied to the active block first, so mount and post-CRUD reloads
/// leave the whole section consistent instead of waiting for the next poll tick.
/// Failures write the section-local polite banner; a fully successful reload
/// clears it after applying its updates. No global `report`/`clear_error`.
async fn reload_configured(handles: &PanelHandles, owned_rows: Vec<ConfiguredHarnessRow>) {
    let generation = handles.reload_gen.get().wrapping_add(1);
    handles.reload_gen.set(generation);
    let snapshot = match fetch_status_snapshot().await {
        Ok(Some(snapshot)) => Some(snapshot),
        // 401: `call` already rendered the login view; stop silently.
        Ok(None) => return,
        Err(error) => {
            if handles.reload_gen.get() != generation {
                return;
            }
            set_status(&handles.status_banner, &error_message(&error));
            None // status unavailable: every configured row is labeled inactive
        }
    };
    if handles.reload_gen.get() != generation {
        return;
    }
    if let Some(snapshot) = snapshot.as_ref() {
        apply_status(handles, snapshot);
    }
    if let Err(error) = rebuild_configured_table(handles, &owned_rows, snapshot.as_ref()) {
        set_status(&handles.status_banner, &error_message(&error));
        return;
    }
    // A fully successful reload (fresh snapshot + rebuilt rows) clears only the
    // section-local banner; a degraded reload keeps its error visible.
    if snapshot.is_some() {
        clear_status(&handles.status_banner);
    }
}

/// Rebuilds ONLY the configured table rows (plain text cells, no listeners) and
/// repopulates `configured_rows` with each row's Runtime cell.
fn rebuild_configured_table(
    handles: &PanelHandles,
    rows: &[ConfiguredHarnessRow],
    snapshot: Option<&RuntimeStatusSnapshot>,
) -> Result<(), JsValue> {
    let mut table_rows = Vec::with_capacity(rows.len());
    let mut configured_rows = Vec::with_capacity(rows.len());
    for row in rows {
        let runtime_cell = text_cell(configured_runtime_label(&row.name, snapshot))?;
        configured_rows.push((row.name.clone(), runtime_cell.clone()));
        table_rows.push(TableRow {
            cells: vec![
                text_cell(&row.name)?,
                text_cell(&row.command)?,
                text_cell(&row.model)?,
                text_cell(enabled_label(row.enabled))?,
                runtime_cell,
            ],
            muted: !row.enabled,
        });
    }
    fill_table(&handles.configured_table, &CONFIGURED_HEADERS, &table_rows)?;
    *handles.configured_rows.borrow_mut() = configured_rows;
    Ok(())
}

/// Mounts the "Runtime Status" section onto `parent`: a fixed active block plus
/// the configured-harnesses table (initially in the empty state) plus ONE
/// section-local status banner, and registers exactly ONE 6 s polling interval
/// whose closure is owned — not forgotten — by the returned view.
pub(crate) fn mount(parent: &Element) -> Result<RuntimeStatusView, JsValue> {
    let panel = section(parent, "Runtime Status")?;

    // One section-local polite status banner for background poll/reload errors:
    // danger styling from the existing `alert alert--error` classes, but
    // `role="status"`/`aria-live="polite"` (not the global #error assertive
    // alert); the existing `:empty` rule hides it when clear.
    let status_banner = element_with_class("p", "alert alert--error", None)?;
    status_banner.set_attribute("role", "status")?;
    status_banner.set_attribute("aria-live", "polite")?;
    append(&panel, &status_banner)?;

    let name_cell = text_cell(PLACEHOLDER)?;
    let runtime_cell = text_cell(PLACEHOLDER)?;
    let state_cell = text_cell(PLACEHOLDER)?;
    let active_turns_cell = text_cell(PLACEHOLDER)?;
    let active_tasks_cell = text_cell(PLACEHOLDER)?;
    let configured_table = element_with_class("div", "table-wrap", None)?;

    let view = RuntimeStatusView {
        handles: PanelHandles {
            name_cell: name_cell.clone(),
            runtime_cell: runtime_cell.clone(),
            state_cell: state_cell.clone(),
            active_turns_cell: active_turns_cell.clone(),
            active_tasks_cell: active_tasks_cell.clone(),
            configured_table: configured_table.clone(),
            configured_rows: Rc::new(RefCell::new(Vec::new())),
            status_banner: status_banner.clone(),
            in_flight: Rc::new(Cell::new(false)),
            reload_gen: Rc::new(Cell::new(0)),
        },
        interval: Rc::new(PollInterval::default()),
    };

    // Active block: five fixed rows (Name / Runtime / State / Active turns /
    // Active tasks); the value cells stay tracked for in-place text updates.
    let active_wrap = element_with_class("div", "table-wrap", None)?;
    let active_rows = [
        ("Name", name_cell),
        ("Runtime", runtime_cell),
        ("State", state_cell),
        ("Active turns", active_turns_cell),
        ("Active tasks", active_tasks_cell),
    ]
    .into_iter()
    .map(|(label, cell)| -> Result<TableRow, JsValue> {
        Ok(TableRow::new(vec![text_cell(label)?, cell]))
    })
    .collect::<Result<Vec<_>, _>>()?;
    fill_table(&active_wrap, &ACTIVE_HEADERS, &active_rows)?;
    append(&panel, &active_wrap)?;

    // Configured harnesses table, starting in the empty state; the harnesses
    // sync funnel pushes the rows on mount and after explicit admin CRUD.
    fill_table(&configured_table, &CONFIGURED_HEADERS, &[])?;
    append(&panel, &configured_table)?;

    // Exactly one interval with one owned closure for this dashboard mount: the
    // closure holds the interval state so polling outlives the returned view, and
    // `PollInterval::stop` releases it instead of leaking it.
    let window = web_sys::window().ok_or_else(|| JsValue::from_str("no window available"))?;
    let tick_handles = view.handles.clone();
    let tick_interval = Rc::clone(&view.interval);
    let closure = Closure::<dyn FnMut()>::new(move || poll_tick(&tick_handles, &tick_interval));
    let handle = window.set_interval_with_callback_and_timeout_and_arguments_0(
        closure.as_ref().unchecked_ref(),
        POLL_INTERVAL_MS,
    )?;
    view.interval.handle.set(Some(handle));
    *view.interval.closure.borrow_mut() = Some(closure);

    Ok(view)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parse_status_reply_reads_active_harness_and_counters() {
        let body = json!({
            "active_harness": { "name": "claude-code", "spawned": true, "active_turns": 2 },
            "active_tasks": 3
        });
        let snapshot = parse_status_reply(&body).expect("valid status reply");
        assert_eq!(snapshot.harness_name, "claude-code");
        assert!(snapshot.spawned);
        assert_eq!(snapshot.active_turns, 2);
        assert_eq!(snapshot.active_tasks, 3);
    }

    #[test]
    fn parse_status_reply_requires_the_harness_name() {
        let missing_name = json!({
            "active_harness": { "spawned": false, "active_turns": 0 },
            "active_tasks": 0
        });
        assert!(parse_status_reply(&missing_name).is_err());

        let missing_harness = json!({ "active_tasks": 1 });
        assert!(parse_status_reply(&missing_harness).is_err());
    }

    #[test]
    fn parse_status_reply_defaults_absent_counters() {
        let body = json!({ "active_harness": { "name": "claude-code" } });
        let snapshot = parse_status_reply(&body).expect("lenient counters");
        assert!(!snapshot.spawned);
        assert_eq!(snapshot.active_turns, 0);
        assert_eq!(snapshot.active_tasks, 0);
    }

    #[test]
    fn labels_cover_not_spawned_idle_and_busy() {
        assert_eq!(runtime_label(false, 0), "not spawned");
        assert_eq!(state_label(false, 0), "—");
        assert_eq!(runtime_label(true, 0), "running");
        assert_eq!(state_label(true, 0), "idle");
        assert_eq!(runtime_label(true, 2), "running");
        assert_eq!(state_label(true, 2), "busy");
    }

    #[test]
    fn labels_stay_truthful_during_transient_first_spawn() {
        // W1: `{spawned: false, active_turns: 1}` can occur while the first
        // spawn is still in flight; the UI must not show "not spawned"/"—"
        // next to an active turn count.
        assert_eq!(runtime_label(false, 1), "running");
        assert_eq!(state_label(false, 1), "busy");
    }

    #[test]
    fn configured_runtime_label_marks_only_the_active_row_live() {
        let snapshot = RuntimeStatusSnapshot {
            harness_name: "claude-code".to_owned(),
            spawned: true,
            active_turns: 0,
            active_tasks: 0,
        };
        assert_eq!(
            configured_runtime_label("claude-code", Some(&snapshot)),
            "running"
        );
        assert_eq!(
            configured_runtime_label("legacy", Some(&snapshot)),
            "inactive (not instantiated)"
        );
        assert_eq!(
            configured_runtime_label("claude-code", None),
            "inactive (not instantiated)"
        );

        // Transient first-spawn window: an active turn keeps the row label live.
        let transient = RuntimeStatusSnapshot {
            harness_name: "claude-code".to_owned(),
            spawned: false,
            active_turns: 1,
            active_tasks: 0,
        };
        assert_eq!(
            configured_runtime_label("claude-code", Some(&transient)),
            "running"
        );
    }

    /// Pure helper-level test only: pins `configured_runtime_label` when the
    /// active name changes. Does NOT exercise `apply_status`, `configured_rows`,
    /// or any DOM — the DOM relabeling loop remains manual browser validation.
    #[test]
    fn pure_helper_configured_runtime_label_follows_active_name_change() {
        // A changed active name (without a configured-table rebuild) cannot leave
        // a stale live label behind: the previously active row reverts to
        // `INACTIVE_LABEL` and the new active row gets the live label.
        let mut snapshot = RuntimeStatusSnapshot {
            harness_name: "claude-code".to_owned(),
            spawned: true,
            active_turns: 0,
            active_tasks: 0,
        };
        assert_eq!(
            configured_runtime_label("claude-code", Some(&snapshot)),
            "running"
        );
        assert_eq!(
            configured_runtime_label("legacy", Some(&snapshot)),
            "inactive (not instantiated)"
        );

        snapshot.harness_name = "legacy".to_owned();
        assert_eq!(
            configured_runtime_label("claude-code", Some(&snapshot)),
            "inactive (not instantiated)"
        );
        assert_eq!(
            configured_runtime_label("legacy", Some(&snapshot)),
            "running"
        );
    }
}
