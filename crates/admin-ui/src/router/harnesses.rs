//! ACP Harnesses panel: form widgets, payload serialization, and table actions.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use serde_json::{Map, Value, json};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::spawn_local;
use web_sys::{Element, HtmlInputElement, HtmlSelectElement, HtmlTextAreaElement};

use crate::{
    TableRow, append, button, call, clear_error, document, element, element_with_class, field,
    fill_table, on, on_click, report, submit_button, text_cell,
};

use crate::forms::{
    clear_status, run_row_action, set_status, status_banner, typed_checkbox_field,
    typed_input_field, typed_textarea_field, wrap_group_field,
};
use crate::mode::mark_advanced;
use crate::parsers::{
    MASKED_ENV_DISPLAY, format_masked_env_lines, json_string_array, opt_trimmed, parse_csv_list,
    parse_env_lines, parse_err, parse_lines_list, parse_optional_uint, parse_required_uint,
    parse_signed_or_zero,
};

use super::{fieldset, permission_select, typed_labeled_select};

#[derive(Debug, Clone)]
struct HarnessOptions {
    allowed_commands: Vec<String>,
    default_workdir: String,
}

impl Default for HarnessOptions {
    fn default() -> Self {
        Self {
            allowed_commands: Vec::new(),
            default_workdir: ".".to_owned(),
        }
    }
}

/// Shared owned row model of one configured harness from `GET /api/router/harnesses`.
/// Parsed once by `load_harnesses` and pushed through the sync funnel so dependent
/// views (Runtime Status) reuse the identical config snapshot — no second config
/// GET and no duplicate parser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConfiguredHarnessRow {
    pub(crate) name: String,
    pub(crate) command: String,
    /// Display-ready model (`"-"` when the server returns no model).
    pub(crate) model: String,
    pub(crate) enabled: bool,
}

/// Parses the `GET /api/router/harnesses` response once into the shared row model.
fn parse_configured_rows(body: &Value) -> Vec<ConfiguredHarnessRow> {
    body.as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|item| {
            let model = field(item, "model");
            ConfiguredHarnessRow {
                name: field(item, "name"),
                command: field(item, "command"),
                model: if model.is_empty() {
                    "-".to_owned()
                } else {
                    model
                },
                enabled: item["enabled"].as_bool().unwrap_or(false),
            }
        })
        .collect()
}

/// Enabled harness names derived from the same parsed rows pushed to dependents.
fn enabled_names_from_rows(rows: &[ConfiguredHarnessRow]) -> Vec<String> {
    rows.iter()
        .filter(|row| row.enabled)
        .map(|row| row.name.clone())
        .filter(|name| !name.is_empty())
        .collect()
}

/// Owned payload pushed through the harnesses sync funnel on mount and after
/// admin CRUD: enabled names for the policy/rules selects plus the parsed
/// configured rows for dependent views. Borrowed only for the synchronous callback.
pub(super) struct HarnessSyncPayload {
    pub(super) enabled_names: Vec<String>,
    pub(super) rows: Vec<ConfiguredHarnessRow>,
}

/// Expanded sync funnel: carries both the enabled names and the parsed rows.
pub(super) type HarnessSyncFn = Rc<dyn Fn(&HarnessSyncPayload) -> Result<(), JsValue>>;

/// Callback receiving the parsed configured rows pushed through the sync funnel
/// on mount and after explicit admin CRUD (e.g. the Runtime Status reload).
pub(crate) type HarnessesChangedFn = Rc<dyn Fn(&[ConfiguredHarnessRow])>;

#[derive(Clone)]
struct HarnessForm {
    name: HtmlInputElement,
    command: HtmlSelectElement,
    model: HtmlInputElement,
    enabled: HtmlInputElement,
    workdir: HtmlInputElement,
    timeout: HtmlInputElement,
    idle_timeout: HtmlInputElement,
    permission: HtmlSelectElement,
    args: HtmlTextAreaElement,
    env: HtmlTextAreaElement,
    cap_domains: HtmlInputElement,
    cap_tags: HtmlInputElement,
    cap_languages: HtmlInputElement,
    cap_priority: HtmlInputElement,
    cap_max_sessions: HtmlInputElement,
    hc_interval: HtmlInputElement,
    hc_threshold: HtmlInputElement,
    hc_cooldown: HtmlInputElement,
    submit: Element,
}

impl HarnessForm {
    fn read_values(&self) -> HarnessFormValues {
        HarnessFormValues {
            name: self.name.value(),
            command: self.command.value(),
            model: self.model.value(),
            enabled: self.enabled.checked(),
            workdir: self.workdir.value(),
            turn_timeout: self.timeout.value(),
            turn_idle_timeout: self.idle_timeout.value(),
            permission_default: self.permission.value(),
            args: self.args.value(),
            env: self.env.value(),
            cap_domains: self.cap_domains.value(),
            cap_tags: self.cap_tags.value(),
            cap_languages: self.cap_languages.value(),
            cap_priority: self.cap_priority.value(),
            cap_max_sessions: self.cap_max_sessions.value(),
            hc_interval: self.hc_interval.value(),
            hc_threshold: self.hc_threshold.value(),
            hc_cooldown: self.hc_cooldown.value(),
        }
    }
}

/// Panel-local handles for the ACP Harnesses management section.
#[derive(Clone)]
pub(super) struct HarnessesView {
    form: HarnessForm,
    table: Element,
    status: Element,
    editing: Rc<RefCell<Option<String>>>,
    masked_env_keys: Rc<RefCell<BTreeSet<String>>>,
    options: Rc<RefCell<HarnessOptions>>,
    sync_harnesses: HarnessSyncFn,
}

/// Plain form values read from [`HarnessForm`] for pure payload construction and unit tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HarnessFormValues {
    pub(crate) name: String,
    pub(crate) command: String,
    pub(crate) model: String,
    pub(crate) enabled: bool,
    pub(crate) workdir: String,
    pub(crate) turn_timeout: String,
    pub(crate) turn_idle_timeout: String,
    pub(crate) permission_default: String,
    pub(crate) args: String,
    pub(crate) env: String,
    pub(crate) cap_domains: String,
    pub(crate) cap_tags: String,
    pub(crate) cap_languages: String,
    pub(crate) cap_priority: String,
    pub(crate) cap_max_sessions: String,
    pub(crate) hc_interval: String,
    pub(crate) hc_threshold: String,
    pub(crate) hc_cooldown: String,
}

/// Pure mapping of one `GET /api/router/harnesses` item into [`HarnessFormValues`],
/// shared by `populate_harness_form` (which keeps every DOM side effect) and by unit
/// tests so the production item-key strings are pinned by native tests. The masked env
/// key set is returned alongside the values because it is a side channel of the env
/// mapping; the workdir default fallback stays in `populate_harness_form`.
pub(crate) fn harness_form_values_from_item(item: &Value) -> (HarnessFormValues, BTreeSet<String>) {
    let (env_text, masked_keys) = item["env"]
        .as_object()
        .map(format_masked_env_lines)
        .unwrap_or_default();
    let caps = &item["capabilities"];
    let hc = &item["health_check"];
    (
        HarnessFormValues {
            name: field(item, "name"),
            command: field(item, "command"),
            model: field(item, "model"),
            enabled: item["enabled"].as_bool().unwrap_or(true),
            workdir: field(item, "workdir"),
            turn_timeout: field(item, "turn_timeout_secs"),
            turn_idle_timeout: field(item, "turn_idle_timeout_secs"),
            permission_default: field(item, "permission_default"),
            args: json_string_array(&item["args"]).join("\n"),
            env: env_text,
            cap_domains: json_string_array(&caps["domains"]).join(", "),
            cap_tags: json_string_array(&caps["tags"]).join(", "),
            cap_languages: json_string_array(&caps["languages"]).join(", "),
            cap_priority: caps["priority"].as_i64().unwrap_or(0).to_string(),
            cap_max_sessions: field(caps, "max_concurrent_sessions"),
            hc_interval: field(hc, "interval_secs"),
            hc_threshold: field(hc, "failure_threshold"),
            hc_cooldown: field(hc, "cooldown_secs"),
        },
        masked_keys,
    )
}

/// Validates form values and builds a JSON body matching `CreateHarnessRequest` (`is_create = true`)
/// or `UpdateHarnessRequest` (`is_create = false`), preserving untouched masked env entries via
/// `{"set": true}`.
pub(crate) fn build_harness_payload(
    values: &HarnessFormValues,
    is_create: bool,
    masked_env_keys: &BTreeSet<String>,
) -> Result<Value, String> {
    let command = values.command.trim();
    if command.is_empty() {
        return Err("Command is required.".to_owned());
    }
    let workdir = opt_trimmed(&values.workdir);
    let turn_timeout_secs = parse_optional_uint::<u64>(&values.turn_timeout, "Turn cap timeout")?;
    let turn_idle_timeout_secs =
        parse_optional_uint::<u64>(&values.turn_idle_timeout, "Idle timeout")?;
    // Mirrors the admin API write-time cross-validation in build_harness_input
    // (crates/admin-api/src/router_routes.rs): when both overrides are present in the
    // form, idle must not exceed the cap (the server stays authoritative).
    if let (Some(cap), Some(idle)) = (turn_timeout_secs, turn_idle_timeout_secs)
        && idle > cap
    {
        return Err("Idle timeout must be at most the turn cap timeout.".to_owned());
    }
    let permission_default = opt_trimmed(&values.permission_default);
    let args = parse_lines_list(&values.args);
    let parsed_env = parse_env_lines(&values.env)?;

    let mut env_payload = Map::new();
    for (key, value) in parsed_env {
        let entry = if !is_create && masked_env_keys.contains(&key) && value == MASKED_ENV_DISPLAY {
            json!({ "set": true })
        } else {
            Value::String(value)
        };
        env_payload.insert(key, entry);
    }

    let domains = parse_csv_list(&values.cap_domains);
    let tags = parse_csv_list(&values.cap_tags);
    let languages = parse_csv_list(&values.cap_languages);
    let priority = parse_signed_or_zero::<i32>(&values.cap_priority, "Priority")?;
    let max_concurrent_sessions =
        parse_optional_uint::<u32>(&values.cap_max_sessions, "Max concurrent sessions")?;

    let interval_secs = parse_required_uint::<u64>(&values.hc_interval, "Health check interval")?;
    let failure_threshold = parse_required_uint::<u32>(&values.hc_threshold, "Failure threshold")?;
    let cooldown_secs = parse_required_uint::<u64>(&values.hc_cooldown, "Cooldown")?;

    let mut payload = Map::new();
    if is_create {
        payload.insert(
            "name".to_owned(),
            Value::String(values.name.trim().to_owned()),
        );
    }
    payload.insert("command".to_owned(), Value::String(command.to_owned()));
    payload.insert("model".to_owned(), json!(opt_trimmed(&values.model)));
    payload.insert("args".to_owned(), json!(args));
    payload.insert("env".to_owned(), Value::Object(env_payload));
    payload.insert("enabled".to_owned(), Value::Bool(values.enabled));
    payload.insert("workdir".to_owned(), json!(workdir));
    payload.insert("turn_timeout_secs".to_owned(), json!(turn_timeout_secs));
    payload.insert(
        "turn_idle_timeout_secs".to_owned(),
        json!(turn_idle_timeout_secs),
    );
    payload.insert("permission_default".to_owned(), json!(permission_default));
    payload.insert(
        "capabilities".to_owned(),
        json!({
            "domains": domains,
            "tags": tags,
            "languages": languages,
            "priority": priority,
            "max_concurrent_sessions": max_concurrent_sessions,
        }),
    );
    payload.insert(
        "health_check".to_owned(),
        json!({
            "interval_secs": interval_secs,
            "failure_threshold": failure_threshold,
            "cooldown_secs": cooldown_secs,
        }),
    );

    Ok(Value::Object(payload))
}

/// Mounts the ACP Harnesses form, status banner, and table into `panel`.
pub(super) fn mount_into(
    panel: &Element,
    sync_harnesses: HarnessSyncFn,
) -> Result<HarnessesView, JsValue> {
    let form_el = element_with_class("form", "stack-form", None)?;
    form_el.set_attribute("novalidate", "")?;
    let status = status_banner()?;
    let table = element_with_class("div", "table-wrap", None)?;

    let core_grid = element_with_class("div", "form-grid", None)?;
    let (name_field, name_input) = typed_input_field(
        "harness-name",
        "text",
        "Name",
        true,
        "Unique identifier for this ACP harness, referenced by router policy and routing rules (cannot be renamed after creation).",
    )?;
    name_input.set_attribute("maxlength", "64")?;
    name_input.set_attribute("placeholder", "e.g. claude-code")?;
    let (cmd_field, cmd_select) = typed_labeled_select(
        "harness-command",
        "Command",
        &[],
        true,
        "Supported ACP harness executable to spawn (loaded from server allowlist).",
    )?;

    let (model_field, model_input) = typed_input_field(
        "harness-model",
        "text",
        "Model",
        false,
        "Optional ACP model ID applied when a session is created or resumed; leave blank to use the harness default.",
    )?;
    model_input.set_attribute("maxlength", "256")?;

    let (enabled_checkbox, enabled_input) =
        typed_checkbox_field("harness-enabled", "Enabled", true)?;
    let enabled_wrap = wrap_group_field(
        "harness-enabled",
        "Status",
        &enabled_checkbox,
        "Controls whether this harness can receive routed traffic and appear as a selectable target in policy and rules.",
    )?;

    let (workdir_field, workdir_input) = typed_input_field(
        "harness-workdir",
        "text",
        "Workdir",
        false,
        "Relative subpath under the server's configured assistant workdir; '.' uses the base directory.",
    )?;
    mark_advanced(&workdir_field)?;
    workdir_input.set_value(".");
    workdir_input.set_attribute("placeholder", ".")?;
    let (timeout_field, timeout_input) = typed_input_field(
        "harness-timeout",
        "number",
        "Turn cap timeout (s)",
        false,
        "Optional absolute cap on the total duration in seconds of a single ACP turn; the turn is cancelled once this cap is exceeded; leave blank to use the server default.",
    )?;
    mark_advanced(&timeout_field)?;
    timeout_input.set_attribute("min", "1")?;
    let (idle_field, idle_input) = typed_input_field(
        "harness-idle-timeout",
        "number",
        "Idle timeout (s)",
        false,
        "Optional maximum silence in seconds between progress updates before the turn is cancelled; rearmed on every progress update and must be at most the turn cap timeout; leave blank to use the server default.",
    )?;
    mark_advanced(&idle_field)?;
    idle_input.set_attribute("min", "1")?;
    let (perm_field, perm_select) = permission_select(
        "harness-permission",
        "Permission default",
        "Default decision for ACP tool permission requests from this harness: Inherit defers to server policy, reject denies, allow approves.",
    )?;
    mark_advanced(&perm_field)?;

    append(&core_grid, &name_field)?;
    append(&core_grid, &cmd_field)?;
    append(&core_grid, &model_field)?;
    append(&core_grid, &enabled_wrap)?;
    append(&core_grid, &workdir_field)?;
    append(&core_grid, &timeout_field)?;
    append(&core_grid, &idle_field)?;
    append(&core_grid, &perm_field)?;
    append(&form_el, &core_grid)?;

    let proc_grid = element_with_class("div", "form-grid", None)?;
    let (args_field, args_area) = typed_textarea_field(
        "harness-args",
        "Arguments (one per line)",
        "Command-line arguments passed to the harness executable, entered one argument per line in order.",
    )?;
    mark_advanced(&args_field)?;
    args_area.set_attribute("placeholder", "--stdio")?;
    let (env_field, env_area) = typed_textarea_field(
        "harness-env",
        "Environment (KEY=VALUE per line; existing values masked)",
        "Environment variables injected into the harness process as KEY=VALUE lines; keep masked placeholders unchanged to preserve existing secrets.",
    )?;
    mark_advanced(&env_field)?;
    env_area.set_attribute("placeholder", "RUST_LOG=info")?;
    append(&proc_grid, &args_field)?;
    append(&proc_grid, &env_field)?;
    append(&form_el, &proc_grid)?;

    let (cap_fieldset, cap_grid) = fieldset("Capabilities")?;
    mark_advanced(&cap_fieldset)?;
    let (domains_field, domains_input) = typed_input_field(
        "harness-cap-domains",
        "text",
        "Domains (comma-separated)",
        false,
        "Comma-separated problem domains this harness handles (for example, code, review), used during capability-first matching.",
    )?;
    let (tags_field, tags_input) = typed_input_field(
        "harness-cap-tags",
        "text",
        "Tags (comma-separated)",
        false,
        "Comma-separated capability tags describing harness strengths (for example, fast, local) for capability-first selection.",
    )?;
    let (langs_field, langs_input) = typed_input_field(
        "harness-cap-languages",
        "text",
        "Languages (comma-separated)",
        false,
        "Comma-separated programming or natural languages supported by this harness (for example, rust, ts) for capability matching.",
    )?;
    let (prio_field, prio_input) = typed_input_field(
        "harness-cap-priority",
        "number",
        "Priority",
        false,
        "Signed integer ranking used to break ties between equally capable harnesses (higher values are preferred; defaults to 0).",
    )?;
    prio_input.set_attribute("value", "0")?;
    let (max_sess_field, max_sess_input) = typed_input_field(
        "harness-cap-max-sessions",
        "number",
        "Max concurrent sessions",
        false,
        "Optional upper limit on simultaneous active ACP sessions for this harness; leave blank for unlimited sessions.",
    )?;
    max_sess_input.set_attribute("min", "1")?;
    append(&cap_grid, &domains_field)?;
    append(&cap_grid, &tags_field)?;
    append(&cap_grid, &langs_field)?;
    append(&cap_grid, &prio_field)?;
    append(&cap_grid, &max_sess_field)?;
    append(&form_el, &cap_fieldset)?;

    let (hc_fieldset, hc_grid) = fieldset("Health check")?;
    mark_advanced(&hc_fieldset)?;
    let (hc_int_field, hc_int_input) = typed_input_field(
        "harness-hc-interval",
        "number",
        "Interval (s)",
        true,
        "How often, in seconds, the router probes this harness to verify it is healthy.",
    )?;
    hc_int_input.set_attribute("min", "1")?;
    hc_int_input.set_attribute("value", "30")?;
    let (hc_thr_field, hc_thr_input) = typed_input_field(
        "harness-hc-threshold",
        "number",
        "Failure threshold",
        true,
        "Number of consecutive health-check failures required before marking the harness unhealthy and avoiding it.",
    )?;
    hc_thr_input.set_attribute("min", "1")?;
    hc_thr_input.set_attribute("value", "3")?;
    let (hc_cool_field, hc_cool_input) = typed_input_field(
        "harness-hc-cooldown",
        "number",
        "Cooldown (s)",
        true,
        "Seconds to wait after a harness is marked unhealthy before allowing traffic or recovery probes again.",
    )?;
    hc_cool_input.set_attribute("min", "1")?;
    hc_cool_input.set_attribute("value", "60")?;
    append(&hc_grid, &hc_int_field)?;
    append(&hc_grid, &hc_thr_field)?;
    append(&hc_grid, &hc_cool_field)?;
    append(&form_el, &hc_fieldset)?;

    let submit = submit_button("Add harness", "btn btn--primary")?;
    let reset_btn = button("Reset", "btn btn--ghost")?;
    let actions = element_with_class("div", "form-actions", None)?;
    append(&actions, &submit)?;
    append(&actions, &reset_btn)?;
    append(&form_el, &actions)?;

    let view = HarnessesView {
        form: HarnessForm {
            name: name_input,
            command: cmd_select,
            model: model_input,
            enabled: enabled_input,
            workdir: workdir_input,
            timeout: timeout_input,
            idle_timeout: idle_input,
            permission: perm_select,
            args: args_area,
            env: env_area,
            cap_domains: domains_input,
            cap_tags: tags_input,
            cap_languages: langs_input,
            cap_priority: prio_input,
            cap_max_sessions: max_sess_input,
            hc_interval: hc_int_input,
            hc_threshold: hc_thr_input,
            hc_cooldown: hc_cool_input,
            submit,
        },
        table: table.clone(),
        status: status.clone(),
        editing: Rc::new(RefCell::new(None)),
        masked_env_keys: Rc::new(RefCell::new(BTreeSet::new())),
        options: Rc::new(RefCell::new(HarnessOptions::default())),
        sync_harnesses,
    };

    let reset_view = view.clone();
    on_click(&reset_btn, move || {
        reset_harness_form(&reset_view);
    })?;

    let submit_view = view.clone();
    on(&form_el, "submit", move |event| {
        event.prevent_default();
        let view = submit_view.clone();
        spawn_local(async move {
            report(submit_harness_form(&view).await);
        });
    })?;

    append(panel, &form_el)?;
    append(panel, &status)?;
    append(panel, &table)?;
    Ok(view)
}

fn remove_legacy_command_option() {
    if let Some(option) = document()
        .ok()
        .and_then(|document| document.get_element_by_id("harness-command-legacy"))
    {
        option.remove();
    }
}

fn reset_harness_form(view: &HarnessesView) {
    remove_legacy_command_option();
    let options = view.options.borrow();
    let default_cmd = options
        .allowed_commands
        .first()
        .map(String::as_str)
        .unwrap_or("");
    let default_workdir = options.default_workdir.as_str();

    *view.editing.borrow_mut() = None;
    view.masked_env_keys.borrow_mut().clear();
    view.form.submit.set_text_content(Some("Add harness"));
    view.form.name.set_disabled(false);
    view.form.name.set_value("");
    view.form.command.set_value(default_cmd);
    view.form.command.set_disabled(false);
    view.form.model.set_value("");
    view.form.enabled.set_checked(true);
    view.form.workdir.set_value(default_workdir);
    view.form.timeout.set_value("");
    view.form.idle_timeout.set_value("");
    view.form.permission.set_value("");
    view.form.args.set_value("");
    view.form.env.set_value("");
    view.form.cap_domains.set_value("");
    view.form.cap_tags.set_value("");
    view.form.cap_languages.set_value("");
    view.form.cap_priority.set_value("0");
    view.form.cap_max_sessions.set_value("");
    view.form.hc_interval.set_value("30");
    view.form.hc_threshold.set_value("3");
    view.form.hc_cooldown.set_value("60");
}

fn populate_harness_form(view: &HarnessesView, item: &Value) -> Result<(), JsValue> {
    remove_legacy_command_option();
    let options = view.options.borrow();
    let (values, masked_keys) = harness_form_values_from_item(item);
    *view.editing.borrow_mut() = Some(values.name.clone());
    view.form.submit.set_text_content(Some("Save harness"));
    view.form.name.set_value(&values.name);
    view.form.name.set_disabled(true);

    let cmd = values.command.clone();
    if options
        .allowed_commands
        .iter()
        .any(|allowed| allowed == &cmd)
    {
        view.form.command.set_value(&cmd);
        view.form.command.set_disabled(false);
    } else {
        let option = element("option", Some(&format!("{cmd} (legacy, read-only)")))?;
        option.set_attribute("id", "harness-command-legacy")?;
        option.set_attribute("value", &cmd)?;
        append(&view.form.command, &option)?;
        view.form.command.set_value(&cmd);
        view.form.command.set_disabled(true);
    }

    view.form.model.set_value(&values.model);
    view.form.enabled.set_checked(values.enabled);

    let workdir_val = if values.workdir.is_empty() {
        options.default_workdir.as_str()
    } else {
        values.workdir.as_str()
    };
    view.form.workdir.set_value(workdir_val);
    view.form.timeout.set_value(&values.turn_timeout);
    view.form.idle_timeout.set_value(&values.turn_idle_timeout);
    view.form.permission.set_value(&values.permission_default);

    view.form.args.set_value(&values.args);
    *view.masked_env_keys.borrow_mut() = masked_keys;
    view.form.env.set_value(&values.env);

    view.form.cap_domains.set_value(&values.cap_domains);
    view.form.cap_tags.set_value(&values.cap_tags);
    view.form.cap_languages.set_value(&values.cap_languages);
    view.form.cap_priority.set_value(&values.cap_priority);
    view.form
        .cap_max_sessions
        .set_value(&values.cap_max_sessions);

    view.form.hc_interval.set_value(&values.hc_interval);
    view.form.hc_threshold.set_value(&values.hc_threshold);
    view.form.hc_cooldown.set_value(&values.hc_cooldown);
    clear_status(&view.status);
    Ok(())
}

async fn submit_harness_form(view: &HarnessesView) -> Result<(), JsValue> {
    clear_error();
    clear_status(&view.status);

    let values = view.form.read_values();
    let editing = view.editing.borrow().clone();
    let masked_keys = view.masked_env_keys.borrow().clone();
    let payload = parse_err(build_harness_payload(
        &values,
        editing.is_none(),
        &masked_keys,
    ))?;

    let (method, path, status_msg) = match editing {
        Some(existing) => (
            "PUT",
            format!("/api/router/harnesses/{existing}"),
            format!("Saved harness '{existing}'."),
        ),
        None => (
            "POST",
            "/api/router/harnesses".to_owned(),
            format!("Added harness '{}'.", values.name.trim()),
        ),
    };

    let Some(_) = call(method, &path, Some(payload)).await? else {
        return Ok(());
    };

    reset_harness_form(view);
    set_status(&view.status, &status_msg);
    load_harnesses(view).await
}

/// Fetches allowed harness commands and jailed workdir metadata from the backend.
pub(super) async fn load_harness_options(view: &HarnessesView) -> Result<(), JsValue> {
    let Some(reply) = call("GET", "/api/router/harness-options", None).await? else {
        return Ok(());
    };
    let allowed_commands = json_string_array(&reply.body["allowed_commands"]);
    let base_workdir = field(&reply.body, "base_workdir");
    let default_raw = field(&reply.body, "default_workdir");
    let default_workdir = if default_raw.is_empty() {
        ".".to_owned()
    } else {
        default_raw
    };

    let current_cmd = view.form.command.value();
    view.form.command.set_text_content(None);
    for cmd in &allowed_commands {
        let opt = element("option", Some(cmd))?;
        opt.set_attribute("value", cmd)?;
        append(&view.form.command, &opt)?;
    }
    if !current_cmd.is_empty() && allowed_commands.iter().any(|c| c == &current_cmd) {
        view.form.command.set_value(&current_cmd);
    } else if let Some(first) = allowed_commands.first() {
        view.form.command.set_value(first);
    }

    if !base_workdir.is_empty() {
        if let Some(help_el) = document()?.get_element_by_id("harness-workdir-help") {
            help_el.set_text_content(Some(&format!(
                "Relative subpath under {base_workdir}; '{default_workdir}' uses the base directory. Absolute paths and '..' are rejected."
            )));
        }
        view.form.workdir.set_attribute(
            "placeholder",
            &format!("{default_workdir} (under {base_workdir})"),
        )?;
    }

    if view.editing.borrow().is_none() {
        view.form.workdir.set_value(&default_workdir);
    }

    *view.options.borrow_mut() = HarnessOptions {
        allowed_commands,
        default_workdir,
    };

    Ok(())
}

/// Fetches harnesses once, pushes the shared sync payload (enabled names + parsed
/// rows) to dependent views, and renders the table.
pub(super) async fn load_harnesses(view: &HarnessesView) -> Result<(), JsValue> {
    let Some(reply) = call("GET", "/api/router/harnesses", None).await? else {
        return Ok(());
    };
    // Parse the single config response once into the shared owned row model;
    // enabled names and dependent views (Runtime Status) derive from these rows.
    let configured_rows = parse_configured_rows(&reply.body);
    let payload = HarnessSyncPayload {
        enabled_names: enabled_names_from_rows(&configured_rows),
        rows: configured_rows,
    };
    (view.sync_harnesses)(&payload)?;

    let items = reply.body.as_array().map(Vec::as_slice).unwrap_or_default();
    let table_rows = items
        .iter()
        .map(|item| harness_row(view, item))
        .collect::<Result<Vec<_>, _>>()?;
    fill_table(
        &view.table,
        &[
            "Name", "Command", "Status", "Domains", "Priority", "Timeout", "Actions",
        ],
        &table_rows,
    )
}

fn harness_row(view: &HarnessesView, item: &Value) -> Result<TableRow, JsValue> {
    let name = field(item, "name");
    let enabled = item["enabled"].as_bool().unwrap_or(false);

    let status_cell = element("td", None)?;
    let badge_class = if enabled {
        "badge"
    } else {
        "badge badge--muted"
    };
    let badge_text = if enabled { "Enabled" } else { "Disabled" };
    append(
        &status_cell,
        &element_with_class("span", badge_class, Some(badge_text))?,
    )?;

    let domains = json_string_array(&item["capabilities"]["domains"]);
    let domains_text = if domains.is_empty() {
        "-".to_owned()
    } else {
        domains.join(", ")
    };

    let priority_text = item["capabilities"]["priority"]
        .as_i64()
        .unwrap_or(0)
        .to_string();

    let timeout_raw = field(item, "turn_timeout_secs");
    let timeout_text = if timeout_raw.is_empty() {
        "-".to_owned()
    } else {
        format!("{timeout_raw}s")
    };

    let actions = element_with_class("td", "table-actions", None)?;

    let edit_btn = button("Edit", "btn btn--secondary btn--sm")?;
    let edit_view = view.clone();
    let edit_item = item.clone();
    on_click(&edit_btn, move || {
        report(populate_harness_form(&edit_view, &edit_item));
    })?;
    append(&actions, &edit_btn)?;

    let (toggle_label, toggle_suffix) = if enabled {
        ("Disable", "disable")
    } else {
        ("Enable", "enable")
    };
    let toggle_btn = button(toggle_label, "btn btn--ghost btn--sm")?;
    let toggle_view = view.clone();
    let toggle_name = name.clone();
    on_click(&toggle_btn, move || {
        let view = toggle_view.clone();
        let path = format!("/api/router/harnesses/{toggle_name}/{toggle_suffix}");
        let msg = if toggle_suffix == "disable" {
            format!("Disabled harness '{toggle_name}'.")
        } else {
            format!("Enabled harness '{toggle_name}'.")
        };
        spawn_local(async move {
            report(
                run_row_action(
                    &view.status,
                    "POST",
                    &path,
                    &msg,
                    None,
                    || {},
                    || load_harnesses(&view),
                )
                .await,
            );
        });
    })?;
    append(&actions, &toggle_btn)?;

    let delete_btn = button("Delete", "btn btn--danger btn--sm")?;
    let del_view = view.clone();
    let del_name = name.clone();
    on_click(&delete_btn, move || {
        let view = del_view.clone();
        let path = format!("/api/router/harnesses/{del_name}");
        let msg = format!("Deleted harness '{del_name}'.");
        let del_name = del_name.clone();
        spawn_local(async move {
            report(
                run_row_action(
                    &view.status,
                    "DELETE",
                    &path,
                    &msg,
                    Some((&view.editing, &del_name)),
                    || reset_harness_form(&view),
                    || load_harnesses(&view),
                )
                .await,
            );
        });
    })?;
    append(&actions, &delete_btn)?;

    Ok(TableRow {
        cells: vec![
            text_cell(&name)?,
            text_cell(&field(item, "command"))?,
            status_cell,
            text_cell(&domains_text)?,
            text_cell(&priority_text)?,
            text_cell(&timeout_text)?,
            actions,
        ],
        muted: !enabled,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_values() -> HarnessFormValues {
        HarnessFormValues {
            name: " claude-code ".to_owned(),
            command: "agy".to_owned(),
            model: " gemini-test ".to_owned(),
            enabled: true,
            workdir: " agent-a ".to_owned(),
            turn_timeout: "120".to_owned(),
            turn_idle_timeout: "60".to_owned(),
            permission_default: "reject".to_owned(),
            args: "--stdio\n--verbose".to_owned(),
            env: "API_KEY=sk-secret\nRUST_LOG=info".to_owned(),
            cap_domains: "code, review".to_owned(),
            cap_tags: "fast, rust".to_owned(),
            cap_languages: "rust, ts".to_owned(),
            cap_priority: "10".to_owned(),
            cap_max_sessions: "4".to_owned(),
            hc_interval: "30".to_owned(),
            hc_threshold: "3".to_owned(),
            hc_cooldown: "60".to_owned(),
        }
    }

    #[test]
    fn build_harness_payload_for_create_matches_dto_schema() {
        let payload = build_harness_payload(&sample_values(), true, &BTreeSet::new())
            .expect("valid create harness payload");

        assert_eq!(
            payload,
            json!({
                "name": "claude-code",
                "command": "agy",
                "model": "gemini-test",
                "args": ["--stdio", "--verbose"],
                "env": {
                    "API_KEY": "sk-secret",
                    "RUST_LOG": "info"
                },
                "enabled": true,
                "workdir": "agent-a",
                "turn_timeout_secs": 120,
                "turn_idle_timeout_secs": 60,
                "permission_default": "reject",
                "capabilities": {
                    "domains": ["code", "review"],
                    "tags": ["fast", "rust"],
                    "languages": ["rust", "ts"],
                    "priority": 10,
                    "max_concurrent_sessions": 4
                },
                "health_check": {
                    "interval_secs": 30,
                    "failure_threshold": 3,
                    "cooldown_secs": 60
                }
            })
        );
    }

    #[test]
    fn build_harness_payload_for_update_preserves_masked_and_updates_plain() {
        let mut values = sample_values();
        values.workdir = "  ".to_owned();
        values.turn_timeout = String::new();
        values.turn_idle_timeout = String::new();
        values.permission_default = String::new();
        values.cap_priority = String::new();
        values.cap_max_sessions = String::new();
        values.env = format!(
            "API_KEY={MASKED_ENV_DISPLAY}\nRUST_LOG=debug\nNEW_UNMASKED={MASKED_ENV_DISPLAY}"
        );
        let masked_keys = BTreeSet::from(["API_KEY".to_owned(), "REMOVED_KEY".to_owned()]);

        let payload =
            build_harness_payload(&values, false, &masked_keys).expect("valid update payload");

        assert!(payload.get("name").is_none());
        assert_eq!(
            payload["env"],
            json!({
                "API_KEY": { "set": true },
                "RUST_LOG": "debug",
                "NEW_UNMASKED": MASKED_ENV_DISPLAY
            })
        );
        assert_eq!(payload["workdir"], Value::Null);
        assert_eq!(payload["turn_timeout_secs"], Value::Null);
        assert_eq!(payload["turn_idle_timeout_secs"], Value::Null);
        assert_eq!(payload["permission_default"], Value::Null);
        assert_eq!(payload["capabilities"]["priority"], 0);
        assert_eq!(
            payload["capabilities"]["max_concurrent_sessions"],
            Value::Null
        );
    }

    #[test]
    fn build_harness_payload_rejects_idle_timeout_above_cap() {
        let mut idle_above_cap = sample_values();
        idle_above_cap.turn_timeout = "120".to_owned();
        idle_above_cap.turn_idle_timeout = "300".to_owned();
        let err = build_harness_payload(&idle_above_cap, true, &BTreeSet::new())
            .expect_err("idle above cap must be rejected");
        assert_eq!(err, "Idle timeout must be at most the turn cap timeout.");

        // idle == cap satisfies the server invariant (idle <= cap).
        let mut idle_equals_cap = sample_values();
        idle_equals_cap.turn_timeout = "120".to_owned();
        idle_equals_cap.turn_idle_timeout = "120".to_owned();
        let payload = build_harness_payload(&idle_equals_cap, true, &BTreeSet::new())
            .expect("idle equal to cap is valid");
        assert_eq!(payload["turn_timeout_secs"], 120);
        assert_eq!(payload["turn_idle_timeout_secs"], 120);

        // Single-sided overrides are accepted; the blank side serializes as null.
        let mut idle_only = sample_values();
        idle_only.turn_timeout = String::new();
        idle_only.turn_idle_timeout = "60".to_owned();
        let payload = build_harness_payload(&idle_only, true, &BTreeSet::new())
            .expect("single-sided idle override is valid");
        assert_eq!(payload["turn_timeout_secs"], Value::Null);
        assert_eq!(payload["turn_idle_timeout_secs"], 60);
    }

    #[test]
    fn harness_form_values_from_item_maps_both_timeout_keys() {
        // Pins the production item-key mapping shared with populate_harness_form through
        // harness_form_values_from_item: both timeout keys map through (120/60), and null
        // overrides map to blank form values (build_harness_payload serializes those blanks
        // as null — covered by the update payload test). The DOM set_value wiring inside
        // populate_harness_form itself remains unpinned by native unit tests (accepted
        // residual; it runs in the browser).
        let item = json!({
            "name": "claude-code",
            "turn_timeout_secs": 120,
            "turn_idle_timeout_secs": 60
        });
        let (values, _) = harness_form_values_from_item(&item);
        assert_eq!(values.turn_timeout, "120");
        assert_eq!(values.turn_idle_timeout, "60");

        let cleared = json!({
            "turn_timeout_secs": null,
            "turn_idle_timeout_secs": null
        });
        let (values, _) = harness_form_values_from_item(&cleared);
        assert_eq!(values.turn_timeout, "");
        assert_eq!(values.turn_idle_timeout, "");
    }

    #[test]
    fn build_harness_payload_rejects_zero_health_check_and_bad_env() {
        let mut zero_interval = sample_values();
        zero_interval.hc_interval = "0".to_owned();
        assert!(build_harness_payload(&zero_interval, true, &BTreeSet::new()).is_err());

        let mut zero_threshold = sample_values();
        zero_threshold.hc_threshold = "0".to_owned();
        assert!(build_harness_payload(&zero_threshold, true, &BTreeSet::new()).is_err());

        let mut zero_cooldown = sample_values();
        zero_cooldown.hc_cooldown = "0".to_owned();
        assert!(build_harness_payload(&zero_cooldown, true, &BTreeSet::new()).is_err());

        let mut bad_env = sample_values();
        bad_env.env = "NOT_A_PAIR".to_owned();
        assert!(build_harness_payload(&bad_env, true, &BTreeSet::new()).is_err());
    }

    #[test]
    fn build_harness_payload_handles_select_commands_dot_workdir_and_empty_command() {
        for cmd in ["agy", "omp", "vibe-acp"] {
            let mut values = sample_values();
            values.command = format!(" {cmd} ");
            values.workdir = ".".to_owned();
            let payload =
                build_harness_payload(&values, true, &BTreeSet::new()).expect("valid payload");
            assert_eq!(payload["command"], cmd);
            assert_eq!(payload["workdir"], ".");
        }

        let mut blank_workdir = sample_values();
        blank_workdir.workdir = "   ".to_owned();
        let payload =
            build_harness_payload(&blank_workdir, true, &BTreeSet::new()).expect("valid payload");
        assert_eq!(payload["workdir"], Value::Null);

        let mut empty_cmd = sample_values();
        empty_cmd.command = "   ".to_owned();
        let err = build_harness_payload(&empty_cmd, true, &BTreeSet::new())
            .expect_err("empty command should fail");
        assert_eq!(err, "Command is required.");
    }

    #[test]
    fn parse_configured_rows_projects_name_command_model_and_enabled() {
        let body = json!([
            {
                "name": "claude-code",
                "command": "agy",
                "model": "gemini-test",
                "enabled": true
            },
            { "name": "legacy", "command": "omp", "model": null, "enabled": false }
        ]);
        let rows = parse_configured_rows(&body);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "claude-code");
        assert_eq!(rows[0].command, "agy");
        assert_eq!(rows[0].model, "gemini-test");
        assert!(rows[0].enabled);
        assert_eq!(rows[1].name, "legacy");
        assert_eq!(rows[1].command, "omp");
        assert_eq!(rows[1].model, "-");
        assert!(!rows[1].enabled);
    }

    #[test]
    fn parse_configured_rows_handles_non_array_body() {
        assert!(parse_configured_rows(&json!({ "error": "nope" })).is_empty());
    }

    #[test]
    fn enabled_names_from_rows_derives_from_the_same_parsed_rows() {
        let rows = parse_configured_rows(&json!([
            { "name": "claude-code", "command": "agy", "model": null, "enabled": true },
            { "name": "legacy", "command": "omp", "model": null, "enabled": false },
            { "name": "", "command": "vibe-acp", "model": null, "enabled": true }
        ]));
        assert_eq!(
            enabled_names_from_rows(&rows),
            vec!["claude-code".to_owned()]
        );
    }
}
