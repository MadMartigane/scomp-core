//! Admin UI panels for ACP Harnesses, Router Policy, and MCP -> ACP Routing Rules.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use serde_json::{Map, Value, json};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::spawn_local;
use web_sys::{Element, HtmlInputElement, HtmlSelectElement, HtmlTextAreaElement};

use crate::{
    TableRow, append, button, call, clear_error, document, element, element_with_class, field,
    fill_table, form_field, input, input_value, on, on_click, report, section, submit_button,
    text_cell,
};

#[derive(Clone)]
struct RouterViews {
    harnesses_table: Element,
    harnesses_status: Element,
    harnesses_submit: Element,
    editing_harness: Rc<RefCell<Option<String>>>,
    policy_default_harness: Element,
    policy_status: Element,
    rule_target_harness: Element,
    rules_table: Element,
    rules_status: Element,
    rules_submit: Element,
    editing_rule: Rc<RefCell<Option<String>>>,
}

/// Mounts the three router configuration panels onto `parent` and triggers initial data loads.
pub(crate) fn mount_router_sections(parent: &Element) -> Result<(), JsValue> {
    let harnesses_panel = section(parent, "ACP Harnesses")?;
    let harnesses_form = element_with_class("form", "stack-form", None)?;
    let harnesses_submit = submit_button("Add harness", "btn btn--primary")?;
    let harnesses_status = status_banner()?;
    let harnesses_table = element_with_class("div", "table-wrap", None)?;

    let policy_panel = section(parent, "Router Policy")?;
    let policy_form = element_with_class("form", "stack-form", None)?;
    let policy_default_harness = build_select_element("policy-default-harness", &[("", "(none)")])?;
    let policy_status = status_banner()?;

    let rules_panel = section(parent, "MCP -> ACP Routing Rules")?;
    let rules_form = element_with_class("form", "stack-form", None)?;
    let rule_target_harness = build_select_element("rule-target", &[])?;
    let rules_submit = submit_button("Add rule", "btn btn--primary")?;
    let rules_status = status_banner()?;
    let rules_table = element_with_class("div", "table-wrap", None)?;

    let views = RouterViews {
        harnesses_table: harnesses_table.clone(),
        harnesses_status: harnesses_status.clone(),
        harnesses_submit: harnesses_submit.clone(),
        editing_harness: Rc::new(RefCell::new(None)),
        policy_default_harness: policy_default_harness.clone(),
        policy_status: policy_status.clone(),
        rule_target_harness: rule_target_harness.clone(),
        rules_table: rules_table.clone(),
        rules_status: rules_status.clone(),
        rules_submit: rules_submit.clone(),
        editing_rule: Rc::new(RefCell::new(None)),
    };

    build_harnesses_form(&harnesses_form, &views)?;
    append(&harnesses_panel, &harnesses_form)?;
    append(&harnesses_panel, &harnesses_status)?;
    append(&harnesses_panel, &harnesses_table)?;

    build_policy_form(&policy_form, &views)?;
    append(&policy_panel, &policy_form)?;
    append(&policy_panel, &policy_status)?;

    build_rules_form(&rules_form, &views)?;
    append(&rules_panel, &rules_form)?;
    append(&rules_panel, &rules_status)?;
    append(&rules_panel, &rules_table)?;

    spawn_initial_loads(&views);
    Ok(())
}

fn spawn_initial_loads(views: &RouterViews) {
    let harness_views = views.clone();
    spawn_local(async move {
        report(load_harnesses_and_policy(&harness_views).await);
    });
    let rule_views = views.clone();
    spawn_local(async move {
        report(load_rules(&rule_views).await);
    });
}

async fn load_harnesses_and_policy(views: &RouterViews) -> Result<(), JsValue> {
    load_harnesses(views).await?;
    load_policy().await
}

// ---- Pure parsing & formatting helpers ----

pub(crate) fn parse_csv_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

pub(crate) fn parse_lines_list(raw: &str) -> Vec<String> {
    raw.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

pub(crate) fn parse_env_lines(raw: &str) -> Result<BTreeMap<String, String>, String> {
    let mut env = BTreeMap::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            return Err(format!(
                "Environment line {} must use KEY=VALUE format",
                idx + 1
            ));
        };
        let key = key.trim();
        if key.is_empty() {
            return Err(format!(
                "Environment line {} has an empty variable name",
                idx + 1
            ));
        }
        env.insert(key.to_owned(), value.to_owned());
    }
    Ok(env)
}

pub(crate) fn format_env_lines(env: &Map<String, Value>) -> String {
    env.iter()
        .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default()))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn parse_optional_u64(raw: &str, label: &str) -> Result<Option<u64>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<u64>()
        .map(Some)
        .map_err(|_| format!("{label} must be a non-negative integer"))
}

pub(crate) fn parse_optional_u32(raw: &str, label: &str) -> Result<Option<u32>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<u32>()
        .map(Some)
        .map_err(|_| format!("{label} must be a non-negative integer"))
}

pub(crate) fn parse_required_u64(raw: &str, label: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} is required"));
    }
    trimmed
        .parse::<u64>()
        .map_err(|_| format!("{label} must be a positive integer"))
}

pub(crate) fn parse_required_u32(raw: &str, label: &str) -> Result<u32, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} is required"));
    }
    trimmed
        .parse::<u32>()
        .map_err(|_| format!("{label} must be a positive integer"))
}

pub(crate) fn parse_i32(raw: &str, label: &str) -> Result<i32, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(0);
    }
    trimmed
        .parse::<i32>()
        .map_err(|_| format!("{label} must be a signed integer"))
}

fn parse_i64(raw: &str, label: &str) -> Result<i64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(0);
    }
    trimmed
        .parse::<i64>()
        .map_err(|_| format!("{label} must be a signed integer"))
}

fn parse_err<T>(result: Result<T, String>) -> Result<T, JsValue> {
    result.map_err(|msg| JsValue::from_str(&msg))
}

// ---- DOM helpers ----

fn status_banner() -> Result<Element, JsValue> {
    let banner = element_with_class("p", "status-banner", None)?;
    banner.set_attribute("role", "status")?;
    banner.set_attribute("aria-live", "polite")?;
    Ok(banner)
}

fn set_status(banner: &Element, message: &str) {
    banner.set_text_content(Some(message));
}

fn clear_status(banner: &Element) {
    banner.set_text_content(None);
}

fn labeled_textarea(id: &str, label_text: &str) -> Result<(Element, Element), JsValue> {
    let wrapper = element_with_class("div", "field", None)?;
    let label = element_with_class("label", "field-label", Some(label_text))?;
    label.set_attribute("for", id)?;
    let area = element_with_class("textarea", "textarea", None)?;
    area.set_id(id);
    append(&wrapper, &label)?;
    append(&wrapper, &area)?;
    Ok((wrapper, area))
}

fn build_select_element(id: &str, options: &[(&str, &str)]) -> Result<Element, JsValue> {
    let select = element_with_class("select", "select", None)?;
    select.set_id(id);
    for (value, label) in options {
        let opt = element("option", Some(label))?;
        opt.set_attribute("value", value)?;
        append(&select, &opt)?;
    }
    Ok(select)
}

fn labeled_select_with_element(
    id: &str,
    label_text: &str,
    select: &Element,
    required: bool,
) -> Result<Element, JsValue> {
    let wrapper = element_with_class("div", "field", None)?;
    let label = element_with_class("label", "field-label", Some(label_text))?;
    label.set_attribute("for", id)?;
    if required {
        select.set_attribute("required", "")?;
    }
    append(&wrapper, &label)?;
    append(&wrapper, select)?;
    Ok(wrapper)
}

fn labeled_select(
    id: &str,
    label_text: &str,
    options: &[(&str, &str)],
    required: bool,
) -> Result<Element, JsValue> {
    let select = build_select_element(id, options)?;
    labeled_select_with_element(id, label_text, &select, required)
}

fn checkbox_field(id: &str, label_text: &str, checked: bool) -> Result<Element, JsValue> {
    let wrapper = element_with_class("label", "checkbox-field", None)?;
    wrapper.set_attribute("for", id)?;
    let box_el = input(id, "checkbox")?;
    if let Ok(html_input) = box_el.clone().dyn_into::<HtmlInputElement>() {
        html_input.set_checked(checked);
    }
    let text = element("span", Some(label_text))?;
    append(&wrapper, &box_el)?;
    append(&wrapper, &text)?;
    Ok(wrapper)
}

fn fieldset(legend_text: &str) -> Result<(Element, Element), JsValue> {
    let group = element_with_class("fieldset", "form-fieldset", None)?;
    let legend = element_with_class("legend", "form-legend", Some(legend_text))?;
    let grid = element_with_class("div", "form-grid", None)?;
    append(&group, &legend)?;
    append(&group, &grid)?;
    Ok((group, grid))
}

fn set_input_value(id: &str, value: &str) -> Result<(), JsValue> {
    let el = document()?
        .get_element_by_id(id)
        .and_then(|found| found.dyn_into::<HtmlInputElement>().ok())
        .ok_or_else(|| JsValue::from_str(&format!("missing input #{id}")))?;
    el.set_value(value);
    Ok(())
}

fn set_input_disabled(id: &str, disabled: bool) -> Result<(), JsValue> {
    let el = document()?
        .get_element_by_id(id)
        .and_then(|found| found.dyn_into::<HtmlInputElement>().ok())
        .ok_or_else(|| JsValue::from_str(&format!("missing input #{id}")))?;
    el.set_disabled(disabled);
    Ok(())
}

fn checkbox_checked(id: &str) -> Result<bool, JsValue> {
    document()?
        .get_element_by_id(id)
        .and_then(|found| found.dyn_into::<HtmlInputElement>().ok())
        .map(|el| el.checked())
        .ok_or_else(|| JsValue::from_str(&format!("missing checkbox #{id}")))
}

fn set_checkbox_checked(id: &str, checked: bool) -> Result<(), JsValue> {
    let el = document()?
        .get_element_by_id(id)
        .and_then(|found| found.dyn_into::<HtmlInputElement>().ok())
        .ok_or_else(|| JsValue::from_str(&format!("missing checkbox #{id}")))?;
    el.set_checked(checked);
    Ok(())
}

fn textarea_value(id: &str) -> Result<String, JsValue> {
    document()?
        .get_element_by_id(id)
        .and_then(|found| found.dyn_into::<HtmlTextAreaElement>().ok())
        .map(|el| el.value())
        .ok_or_else(|| JsValue::from_str(&format!("missing textarea #{id}")))
}

fn set_textarea_value(id: &str, value: &str) -> Result<(), JsValue> {
    let el = document()?
        .get_element_by_id(id)
        .and_then(|found| found.dyn_into::<HtmlTextAreaElement>().ok())
        .ok_or_else(|| JsValue::from_str(&format!("missing textarea #{id}")))?;
    el.set_value(value);
    Ok(())
}

fn select_value(id: &str) -> Result<String, JsValue> {
    document()?
        .get_element_by_id(id)
        .and_then(|found| found.dyn_into::<HtmlSelectElement>().ok())
        .map(|el| el.value())
        .ok_or_else(|| JsValue::from_str(&format!("missing select #{id}")))
}

fn set_select_value(id: &str, value: &str) -> Result<(), JsValue> {
    let el = document()?
        .get_element_by_id(id)
        .and_then(|found| found.dyn_into::<HtmlSelectElement>().ok())
        .ok_or_else(|| JsValue::from_str(&format!("missing select #{id}")))?;
    el.set_value(value);
    Ok(())
}

fn json_string_array(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn opt_string_from_input(raw: String) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

// ---- Panel 1: ACP Harnesses ----

fn build_harnesses_form(form: &Element, views: &RouterViews) -> Result<(), JsValue> {
    let core_grid = element_with_class("div", "form-grid", None)?;
    let (name_field, name_input) = form_field("harness-name", "text", "Name", true)?;
    name_input.set_attribute("maxlength", "64")?;
    name_input.set_attribute("placeholder", "e.g. claude-code")?;
    let (cmd_field, cmd_input) = form_field("harness-command", "text", "Command", true)?;
    cmd_input.set_attribute("maxlength", "256")?;
    cmd_input.set_attribute("placeholder", "e.g. claude-code-acp")?;
    let enabled_wrap = element_with_class("div", "field", None)?;
    append(
        &enabled_wrap,
        &element_with_class("span", "field-label", Some("Status"))?,
    )?;
    append(
        &enabled_wrap,
        &checkbox_field("harness-enabled", "Enabled", true)?,
    )?;
    let (workdir_field, _) = form_field("harness-workdir", "text", "Workdir", false)?;
    let (timeout_field, timeout_input) =
        form_field("harness-timeout", "number", "Turn timeout (s)", false)?;
    timeout_input.set_attribute("min", "1")?;
    let perm_field = labeled_select(
        "harness-permission",
        "Permission default",
        &[("", "Inherit"), ("reject", "reject"), ("allow", "allow")],
        false,
    )?;

    append(&core_grid, &name_field)?;
    append(&core_grid, &cmd_field)?;
    append(&core_grid, &enabled_wrap)?;
    append(&core_grid, &workdir_field)?;
    append(&core_grid, &timeout_field)?;
    append(&core_grid, &perm_field)?;
    append(form, &core_grid)?;

    let proc_grid = element_with_class("div", "form-grid", None)?;
    let (args_field, args_area) = labeled_textarea("harness-args", "Arguments (one per line)")?;
    args_area.set_attribute("placeholder", "--stdio")?;
    let (env_field, env_area) =
        labeled_textarea("harness-env", "Environment (KEY=VALUE per line)")?;
    env_area.set_attribute("placeholder", "RUST_LOG=info")?;
    append(&proc_grid, &args_field)?;
    append(&proc_grid, &env_field)?;
    append(form, &proc_grid)?;

    let (cap_fieldset, cap_grid) = fieldset("Capabilities")?;
    let (domains_field, _) = form_field(
        "harness-cap-domains",
        "text",
        "Domains (comma-separated)",
        false,
    )?;
    let (tags_field, _) = form_field("harness-cap-tags", "text", "Tags (comma-separated)", false)?;
    let (langs_field, _) = form_field(
        "harness-cap-languages",
        "text",
        "Languages (comma-separated)",
        false,
    )?;
    let (prio_field, prio_input) = form_field("harness-cap-priority", "number", "Priority", false)?;
    prio_input.set_attribute("value", "0")?;
    let (max_sess_field, max_sess_input) = form_field(
        "harness-cap-max-sessions",
        "number",
        "Max concurrent sessions",
        false,
    )?;
    max_sess_input.set_attribute("min", "1")?;
    append(&cap_grid, &domains_field)?;
    append(&cap_grid, &tags_field)?;
    append(&cap_grid, &langs_field)?;
    append(&cap_grid, &prio_field)?;
    append(&cap_grid, &max_sess_field)?;
    append(form, &cap_fieldset)?;

    let (hc_fieldset, hc_grid) = fieldset("Health check")?;
    let (hc_int_field, hc_int_input) =
        form_field("harness-hc-interval", "number", "Interval (s)", true)?;
    hc_int_input.set_attribute("min", "1")?;
    hc_int_input.set_attribute("value", "30")?;
    let (hc_thr_field, hc_thr_input) =
        form_field("harness-hc-threshold", "number", "Failure threshold", true)?;
    hc_thr_input.set_attribute("min", "1")?;
    hc_thr_input.set_attribute("value", "3")?;
    let (hc_cool_field, hc_cool_input) =
        form_field("harness-hc-cooldown", "number", "Cooldown (s)", true)?;
    hc_cool_input.set_attribute("min", "1")?;
    hc_cool_input.set_attribute("value", "60")?;
    append(&hc_grid, &hc_int_field)?;
    append(&hc_grid, &hc_thr_field)?;
    append(&hc_grid, &hc_cool_field)?;
    append(form, &hc_fieldset)?;

    let actions = element_with_class("div", "form-actions", None)?;
    let reset_btn = button("Reset", "btn btn--ghost")?;
    append(&actions, &views.harnesses_submit)?;
    append(&actions, &reset_btn)?;
    append(form, &actions)?;

    let reset_views = views.clone();
    on_click(&reset_btn, move || {
        report(reset_harness_form(&reset_views));
    })?;

    let submit_views = views.clone();
    on(form, "submit", move |event| {
        event.prevent_default();
        let views = submit_views.clone();
        spawn_local(async move {
            report(submit_harness_form(&views).await);
        });
    })?;

    Ok(())
}

fn reset_harness_form(views: &RouterViews) -> Result<(), JsValue> {
    *views.editing_harness.borrow_mut() = None;
    views.harnesses_submit.set_text_content(Some("Add harness"));
    set_input_disabled("harness-name", false)?;
    set_input_value("harness-name", "")?;
    set_input_value("harness-command", "")?;
    set_checkbox_checked("harness-enabled", true)?;
    set_input_value("harness-workdir", "")?;
    set_input_value("harness-timeout", "")?;
    set_select_value("harness-permission", "")?;
    set_textarea_value("harness-args", "")?;
    set_textarea_value("harness-env", "")?;
    set_input_value("harness-cap-domains", "")?;
    set_input_value("harness-cap-tags", "")?;
    set_input_value("harness-cap-languages", "")?;
    set_input_value("harness-cap-priority", "0")?;
    set_input_value("harness-cap-max-sessions", "")?;
    set_input_value("harness-hc-interval", "30")?;
    set_input_value("harness-hc-threshold", "3")?;
    set_input_value("harness-hc-cooldown", "60")?;
    Ok(())
}

fn populate_harness_form(views: &RouterViews, item: &Value) -> Result<(), JsValue> {
    let name = field(item, "name");
    *views.editing_harness.borrow_mut() = Some(name.clone());
    views
        .harnesses_submit
        .set_text_content(Some("Save harness"));
    set_input_value("harness-name", &name)?;
    set_input_disabled("harness-name", true)?;
    set_input_value("harness-command", &field(item, "command"))?;
    set_checkbox_checked("harness-enabled", item["enabled"].as_bool().unwrap_or(true))?;
    set_input_value("harness-workdir", &field(item, "workdir"))?;
    set_input_value("harness-timeout", &field(item, "turn_timeout_secs"))?;
    set_select_value("harness-permission", &field(item, "permission_default"))?;

    let args = json_string_array(&item["args"]).join("\n");
    set_textarea_value("harness-args", &args)?;
    let env_text = item["env"]
        .as_object()
        .map(format_env_lines)
        .unwrap_or_default();
    set_textarea_value("harness-env", &env_text)?;

    let caps = &item["capabilities"];
    set_input_value(
        "harness-cap-domains",
        &json_string_array(&caps["domains"]).join(", "),
    )?;
    set_input_value(
        "harness-cap-tags",
        &json_string_array(&caps["tags"]).join(", "),
    )?;
    set_input_value(
        "harness-cap-languages",
        &json_string_array(&caps["languages"]).join(", "),
    )?;
    let prio = caps["priority"].as_i64().unwrap_or(0).to_string();
    set_input_value("harness-cap-priority", &prio)?;
    set_input_value(
        "harness-cap-max-sessions",
        &field(caps, "max_concurrent_sessions"),
    )?;

    let hc = &item["health_check"];
    set_input_value("harness-hc-interval", &field(hc, "interval_secs"))?;
    set_input_value("harness-hc-threshold", &field(hc, "failure_threshold"))?;
    set_input_value("harness-hc-cooldown", &field(hc, "cooldown_secs"))?;
    clear_status(&views.harnesses_status);
    Ok(())
}

async fn submit_harness_form(views: &RouterViews) -> Result<(), JsValue> {
    clear_error();
    clear_status(&views.harnesses_status);

    let name = input_value("harness-name")?;
    let command = input_value("harness-command")?;
    let enabled = checkbox_checked("harness-enabled")?;
    let workdir = opt_string_from_input(input_value("harness-workdir")?);
    let turn_timeout_secs = parse_err(parse_optional_u64(
        &input_value("harness-timeout")?,
        "Turn timeout",
    ))?;
    let permission_default = opt_string_from_input(select_value("harness-permission")?);
    let args = parse_lines_list(&textarea_value("harness-args")?);
    let env = parse_err(parse_env_lines(&textarea_value("harness-env")?))?;

    let domains = parse_csv_list(&input_value("harness-cap-domains")?);
    let tags = parse_csv_list(&input_value("harness-cap-tags")?);
    let languages = parse_csv_list(&input_value("harness-cap-languages")?);
    let priority = parse_err(parse_i32(&input_value("harness-cap-priority")?, "Priority"))?;
    let max_concurrent_sessions = parse_err(parse_optional_u32(
        &input_value("harness-cap-max-sessions")?,
        "Max concurrent sessions",
    ))?;

    let interval_secs = parse_err(parse_required_u64(
        &input_value("harness-hc-interval")?,
        "Health check interval",
    ))?;
    let failure_threshold = parse_err(parse_required_u32(
        &input_value("harness-hc-threshold")?,
        "Failure threshold",
    ))?;
    let cooldown_secs = parse_err(parse_required_u64(
        &input_value("harness-hc-cooldown")?,
        "Cooldown",
    ))?;

    let mut payload = Map::new();
    let editing = views.editing_harness.borrow().clone();
    if editing.is_none() {
        payload.insert("name".to_owned(), Value::String(name.trim().to_owned()));
    }
    payload.insert("command".to_owned(), Value::String(command));
    payload.insert("args".to_owned(), json!(args));
    payload.insert("env".to_owned(), json!(env));
    payload.insert("enabled".to_owned(), Value::Bool(enabled));
    payload.insert("workdir".to_owned(), json!(workdir));
    payload.insert("turn_timeout_secs".to_owned(), json!(turn_timeout_secs));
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

    let (method, path, status_msg) = match editing {
        Some(existing) => (
            "PUT",
            format!("/api/router/harnesses/{existing}"),
            format!("Saved harness '{existing}'."),
        ),
        None => (
            "POST",
            "/api/router/harnesses".to_owned(),
            format!("Added harness '{}'.", name.trim()),
        ),
    };

    let Some(_) = call(method, &path, Some(Value::Object(payload))).await? else {
        return Ok(());
    };

    reset_harness_form(views)?;
    set_status(&views.harnesses_status, &status_msg);
    load_harnesses(views).await
}

async fn load_harnesses(views: &RouterViews) -> Result<(), JsValue> {
    let Some(reply) = call("GET", "/api/router/harnesses", None).await? else {
        return Ok(());
    };
    let harnesses = reply.body.as_array().map(Vec::as_slice).unwrap_or_default();
    refresh_harness_selects(views, harnesses)?;
    let rows = harnesses
        .iter()
        .map(|item| harness_row(views, item))
        .collect::<Result<Vec<_>, _>>()?;
    fill_table(
        &views.harnesses_table,
        &[
            "Name", "Command", "Status", "Domains", "Priority", "Timeout", "Actions",
        ],
        &rows,
    )
}

fn refresh_harness_selects(views: &RouterViews, harnesses: &[Value]) -> Result<(), JsValue> {
    let enabled_names: Vec<String> = harnesses
        .iter()
        .filter(|item| item["enabled"].as_bool().unwrap_or(false))
        .map(|item| field(item, "name"))
        .filter(|name| !name.is_empty())
        .collect();

    sync_select_options(&views.policy_default_harness, &enabled_names, true)?;
    sync_select_options(&views.rule_target_harness, &enabled_names, false)?;
    Ok(())
}

fn sync_select_options(
    select_el: &Element,
    names: &[String],
    include_none: bool,
) -> Result<(), JsValue> {
    let current = select_el
        .clone()
        .dyn_into::<HtmlSelectElement>()
        .map(|el| el.value())
        .unwrap_or_default();

    select_el.set_text_content(None);
    if include_none {
        let none_opt = element("option", Some("(none)"))?;
        none_opt.set_attribute("value", "")?;
        append(select_el, &none_opt)?;
    } else if names.is_empty() {
        let empty_opt = element("option", Some("(no enabled harnesses)"))?;
        empty_opt.set_attribute("value", "")?;
        append(select_el, &empty_opt)?;
    }

    for name in names {
        let opt = element("option", Some(name))?;
        opt.set_attribute("value", name)?;
        append(select_el, &opt)?;
    }

    if let Ok(select) = select_el.clone().dyn_into::<HtmlSelectElement>() {
        if !current.is_empty() && names.iter().any(|n| n == &current) {
            select.set_value(&current);
        } else if include_none {
            select.set_value("");
        } else if let Some(first) = names.first() {
            select.set_value(first);
        }
    }
    Ok(())
}

fn harness_row(views: &RouterViews, item: &Value) -> Result<TableRow, JsValue> {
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
    let edit_views = views.clone();
    let edit_item = item.clone();
    on_click(&edit_btn, move || {
        report(populate_harness_form(&edit_views, &edit_item));
    })?;
    append(&actions, &edit_btn)?;

    let (toggle_label, toggle_suffix) = if enabled {
        ("Disable", "disable")
    } else {
        ("Enable", "enable")
    };
    let toggle_btn = button(toggle_label, "btn btn--ghost btn--sm")?;
    let toggle_views = views.clone();
    let toggle_name = name.clone();
    on_click(&toggle_btn, move || {
        let views = toggle_views.clone();
        let path = format!("/api/router/harnesses/{toggle_name}/{toggle_suffix}");
        let msg = if toggle_suffix == "disable" {
            format!("Disabled harness '{toggle_name}'.")
        } else {
            format!("Enabled harness '{toggle_name}'.")
        };
        spawn_local(async move {
            report(harness_action(&views, "POST", &path, &msg, None).await);
        });
    })?;
    append(&actions, &toggle_btn)?;

    let delete_btn = button("Delete", "btn btn--danger btn--sm")?;
    let del_views = views.clone();
    let del_name = name.clone();
    on_click(&delete_btn, move || {
        let views = del_views.clone();
        let path = format!("/api/router/harnesses/{del_name}");
        let msg = format!("Deleted harness '{del_name}'.");
        let del_name = del_name.clone();
        spawn_local(async move {
            report(harness_action(&views, "DELETE", &path, &msg, Some(&del_name)).await);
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

async fn harness_action(
    views: &RouterViews,
    method: &str,
    path: &str,
    status_msg: &str,
    deleted_name: Option<&str>,
) -> Result<(), JsValue> {
    clear_error();
    clear_status(&views.harnesses_status);
    let Some(_) = call(method, path, None).await? else {
        return Ok(());
    };
    if let Some(name) = deleted_name
        && views.editing_harness.borrow().as_deref() == Some(name)
    {
        reset_harness_form(views)?;
    }
    set_status(&views.harnesses_status, status_msg);
    load_harnesses(views).await
}

// ---- Panel 2: Router Policy ----

fn build_policy_form(form: &Element, views: &RouterViews) -> Result<(), JsValue> {
    let core_grid = element_with_class("div", "form-grid", None)?;
    let strategy_field = labeled_select(
        "policy-strategy",
        "Strategy",
        &[
            ("capability_first", "capability_first"),
            ("rules_only", "rules_only"),
            ("default_only", "default_only"),
        ],
        true,
    )?;
    let default_harness_field = labeled_select_with_element(
        "policy-default-harness",
        "Default harness",
        &views.policy_default_harness,
        false,
    )?;
    let reroute_wrap = element_with_class("div", "field", None)?;
    append(
        &reroute_wrap,
        &element_with_class("span", "field-label", Some("Conversation reroute"))?,
    )?;
    append(
        &reroute_wrap,
        &checkbox_field("policy-reroute", "Allow conversation reroute", false)?,
    )?;
    append(&core_grid, &strategy_field)?;
    append(&core_grid, &default_harness_field)?;
    append(&core_grid, &reroute_wrap)?;
    append(form, &core_grid)?;

    let (cls_fieldset, cls_grid) = fieldset("Classifier")?;
    let cls_kind_field = labeled_select(
        "policy-classifier-kind",
        "Kind",
        &[
            ("rules", "rules"),
            ("external_http", "external_http"),
            ("composite", "composite"),
        ],
        true,
    )?;
    let (cls_timeout_field, cls_timeout_input) =
        form_field("policy-classifier-timeout", "number", "Timeout (ms)", true)?;
    cls_timeout_input.set_attribute("min", "1")?;
    cls_timeout_input.set_attribute("value", "500")?;
    let (cls_endpoint_field, cls_endpoint_input) =
        form_field("policy-classifier-endpoint", "text", "Endpoint", false)?;
    cls_endpoint_input.set_attribute("placeholder", "classifier.internal/classify")?;
    append(&cls_grid, &cls_kind_field)?;
    append(&cls_grid, &cls_timeout_field)?;
    append(&cls_grid, &cls_endpoint_field)?;
    append(form, &cls_fieldset)?;

    let (audit_fieldset, audit_grid) = fieldset("Audit")?;
    let (cap_field, cap_input) =
        form_field("policy-audit-capacity", "number", "Channel capacity", true)?;
    cap_input.set_attribute("min", "1")?;
    cap_input.set_attribute("value", "1024")?;
    let drop_field = labeled_select(
        "policy-audit-drop",
        "Drop policy",
        &[
            ("drop_newest", "drop_newest"),
            ("block_with_timeout", "block_with_timeout"),
        ],
        true,
    )?;
    let (block_field, block_input) = form_field(
        "policy-audit-block-timeout",
        "number",
        "Block timeout (ms)",
        true,
    )?;
    block_input.set_attribute("min", "1")?;
    block_input.set_attribute("value", "50")?;
    let (batch_field, batch_input) =
        form_field("policy-audit-batch-size", "number", "Batch size", true)?;
    batch_input.set_attribute("min", "1")?;
    batch_input.set_attribute("value", "64")?;
    let (flush_field, flush_input) = form_field(
        "policy-audit-flush-interval",
        "number",
        "Flush interval (ms)",
        true,
    )?;
    flush_input.set_attribute("min", "1")?;
    flush_input.set_attribute("value", "500")?;

    let sinks_wrap = element_with_class("div", "field", None)?;
    append(
        &sinks_wrap,
        &element_with_class("span", "field-label", Some("Sinks"))?,
    )?;
    let sinks_group = element_with_class("div", "checkbox-group", None)?;
    append(
        &sinks_group,
        &checkbox_field("policy-sink-tracing", "tracing_json", true)?,
    )?;
    append(
        &sinks_group,
        &checkbox_field("policy-sink-sqlite", "sqlite_batch", false)?,
    )?;
    append(&sinks_wrap, &sinks_group)?;

    append(&audit_grid, &cap_field)?;
    append(&audit_grid, &drop_field)?;
    append(&audit_grid, &block_field)?;
    append(&audit_grid, &batch_field)?;
    append(&audit_grid, &flush_field)?;
    append(&audit_grid, &sinks_wrap)?;
    append(form, &audit_fieldset)?;

    let actions = element_with_class("div", "form-actions", None)?;
    append(
        &actions,
        &submit_button("Save router policy", "btn btn--primary")?,
    )?;
    append(form, &actions)?;

    let submit_views = views.clone();
    on(form, "submit", move |event| {
        event.prevent_default();
        let views = submit_views.clone();
        spawn_local(async move {
            report(submit_policy_form(&views).await);
        });
    })?;

    Ok(())
}

async fn load_policy() -> Result<(), JsValue> {
    let Some(reply) = call("GET", "/api/router/config", None).await? else {
        return Ok(());
    };
    let cfg = &reply.body;
    set_select_value("policy-strategy", &field(cfg, "strategy"))?;
    set_select_value("policy-default-harness", &field(cfg, "default_harness"))?;
    set_checkbox_checked(
        "policy-reroute",
        cfg["allow_conversation_reroute"].as_bool().unwrap_or(false),
    )?;

    let cls = &cfg["classifier"];
    set_select_value("policy-classifier-kind", &field(cls, "kind"))?;
    set_input_value("policy-classifier-timeout", &field(cls, "timeout_ms"))?;
    set_input_value("policy-classifier-endpoint", &field(cls, "endpoint"))?;

    let audit = &cfg["audit"];
    set_input_value("policy-audit-capacity", &field(audit, "channel_capacity"))?;
    set_select_value("policy-audit-drop", &field(audit, "drop_policy"))?;
    set_input_value(
        "policy-audit-block-timeout",
        &field(audit, "block_timeout_ms"),
    )?;
    set_input_value("policy-audit-batch-size", &field(audit, "batch_size"))?;
    set_input_value(
        "policy-audit-flush-interval",
        &field(audit, "flush_interval_ms"),
    )?;

    let sinks = json_string_array(&audit["sinks"]);
    set_checkbox_checked(
        "policy-sink-tracing",
        sinks.iter().any(|s| s == "tracing_json"),
    )?;
    set_checkbox_checked(
        "policy-sink-sqlite",
        sinks.iter().any(|s| s == "sqlite_batch"),
    )?;
    Ok(())
}

async fn submit_policy_form(views: &RouterViews) -> Result<(), JsValue> {
    clear_error();
    clear_status(&views.policy_status);

    let strategy = select_value("policy-strategy")?;
    let default_harness = opt_string_from_input(select_value("policy-default-harness")?);
    let allow_conversation_reroute = checkbox_checked("policy-reroute")?;

    let classifier_kind = select_value("policy-classifier-kind")?;
    let classifier_timeout = parse_err(parse_required_u64(
        &input_value("policy-classifier-timeout")?,
        "Classifier timeout",
    ))?;
    let classifier_endpoint = opt_string_from_input(input_value("policy-classifier-endpoint")?);

    let channel_capacity = parse_err(parse_required_u32(
        &input_value("policy-audit-capacity")?,
        "Channel capacity",
    ))?;
    let drop_policy = select_value("policy-audit-drop")?;
    let block_timeout_ms = parse_err(parse_required_u64(
        &input_value("policy-audit-block-timeout")?,
        "Block timeout",
    ))?;
    let batch_size = parse_err(parse_required_u32(
        &input_value("policy-audit-batch-size")?,
        "Batch size",
    ))?;
    let flush_interval_ms = parse_err(parse_required_u64(
        &input_value("policy-audit-flush-interval")?,
        "Flush interval",
    ))?;

    let mut sinks = Vec::new();
    if checkbox_checked("policy-sink-tracing")? {
        sinks.push("tracing_json");
    }
    if checkbox_checked("policy-sink-sqlite")? {
        sinks.push("sqlite_batch");
    }

    let payload = json!({
        "strategy": strategy,
        "default_harness": default_harness,
        "allow_conversation_reroute": allow_conversation_reroute,
        "classifier": {
            "kind": classifier_kind,
            "timeout_ms": classifier_timeout,
            "endpoint": classifier_endpoint,
        },
        "audit": {
            "channel_capacity": channel_capacity,
            "drop_policy": drop_policy,
            "block_timeout_ms": block_timeout_ms,
            "sinks": sinks,
            "batch_size": batch_size,
            "flush_interval_ms": flush_interval_ms,
        }
    });

    let Some(_) = call("PUT", "/api/router/config", Some(payload)).await? else {
        return Ok(());
    };
    set_status(&views.policy_status, "Saved router policy.");
    load_policy().await
}

// ---- Panel 3: MCP -> ACP Routing Rules ----

fn build_rules_form(form: &Element, views: &RouterViews) -> Result<(), JsValue> {
    let grid = element_with_class("div", "form-grid", None)?;
    let (id_field, id_input) = form_field("rule-id", "text", "Rule ID", true)?;
    id_input.set_attribute("maxlength", "64")?;
    id_input.set_attribute("placeholder", "e.g. rust-refactor")?;
    let (pos_field, pos_input) = form_field("rule-position", "number", "Position", true)?;
    pos_input.set_attribute("value", "0")?;
    let target_field = labeled_select_with_element(
        "rule-target",
        "Target harness",
        &views.rule_target_harness,
        true,
    )?;
    let (fallbacks_field, _) = form_field(
        "rule-fallbacks",
        "text",
        "Fallback harnesses (comma-separated)",
        false,
    )?;
    let (domains_field, _) = form_field(
        "rule-domains",
        "text",
        "Match domains (comma-separated)",
        false,
    )?;
    let (keywords_field, _) = form_field(
        "rule-keywords",
        "text",
        "Match keywords (comma-separated)",
        false,
    )?;
    let (mime_field, _) = form_field(
        "rule-mime-types",
        "text",
        "Match MIME types (comma-separated)",
        false,
    )?;
    let (timeout_field, timeout_input) =
        form_field("rule-timeout", "number", "Timeout override (s)", false)?;
    timeout_input.set_attribute("min", "1")?;
    let perm_field = labeled_select(
        "rule-permission",
        "Permission override",
        &[("", "Inherit"), ("reject", "reject"), ("allow", "allow")],
        false,
    )?;

    append(&grid, &id_field)?;
    append(&grid, &pos_field)?;
    append(&grid, &target_field)?;
    append(&grid, &fallbacks_field)?;
    append(&grid, &domains_field)?;
    append(&grid, &keywords_field)?;
    append(&grid, &mime_field)?;
    append(&grid, &timeout_field)?;
    append(&grid, &perm_field)?;
    append(form, &grid)?;

    let actions = element_with_class("div", "form-actions", None)?;
    let reset_btn = button("Reset", "btn btn--ghost")?;
    append(&actions, &views.rules_submit)?;
    append(&actions, &reset_btn)?;
    append(form, &actions)?;

    let reset_views = views.clone();
    on_click(&reset_btn, move || {
        report(reset_rule_form(&reset_views));
    })?;

    let submit_views = views.clone();
    on(form, "submit", move |event| {
        event.prevent_default();
        let views = submit_views.clone();
        spawn_local(async move {
            report(submit_rule_form(&views).await);
        });
    })?;

    Ok(())
}

fn reset_rule_form(views: &RouterViews) -> Result<(), JsValue> {
    *views.editing_rule.borrow_mut() = None;
    views.rules_submit.set_text_content(Some("Add rule"));
    set_input_disabled("rule-id", false)?;
    set_input_value("rule-id", "")?;
    set_input_value("rule-position", "0")?;
    set_input_value("rule-fallbacks", "")?;
    set_input_value("rule-domains", "")?;
    set_input_value("rule-keywords", "")?;
    set_input_value("rule-mime-types", "")?;
    set_input_value("rule-timeout", "")?;
    set_select_value("rule-permission", "")?;
    Ok(())
}

fn populate_rule_form(views: &RouterViews, item: &Value) -> Result<(), JsValue> {
    let id = field(item, "id");
    *views.editing_rule.borrow_mut() = Some(id.clone());
    views.rules_submit.set_text_content(Some("Save rule"));
    set_input_value("rule-id", &id)?;
    set_input_disabled("rule-id", true)?;
    set_input_value("rule-position", &field(item, "position"))?;
    set_select_value("rule-target", &field(item, "target_harness"))?;
    set_input_value(
        "rule-fallbacks",
        &json_string_array(&item["fallback_harnesses"]).join(", "),
    )?;
    set_input_value(
        "rule-domains",
        &json_string_array(&item["match_domains"]).join(", "),
    )?;
    set_input_value(
        "rule-keywords",
        &json_string_array(&item["match_keywords"]).join(", "),
    )?;
    set_input_value(
        "rule-mime-types",
        &json_string_array(&item["match_mime_types"]).join(", "),
    )?;
    set_input_value("rule-timeout", &field(item, "timeout_secs"))?;
    set_select_value("rule-permission", &field(item, "permission_override"))?;
    clear_status(&views.rules_status);
    Ok(())
}

async fn submit_rule_form(views: &RouterViews) -> Result<(), JsValue> {
    clear_error();
    clear_status(&views.rules_status);

    let id = input_value("rule-id")?;
    let position = parse_err(parse_i64(&input_value("rule-position")?, "Position"))?;
    let target_harness = select_value("rule-target")?;
    let fallback_harnesses = parse_csv_list(&input_value("rule-fallbacks")?);
    let match_domains = parse_csv_list(&input_value("rule-domains")?);
    let match_keywords = parse_csv_list(&input_value("rule-keywords")?);
    let match_mime_types = parse_csv_list(&input_value("rule-mime-types")?);
    let timeout_secs = parse_err(parse_optional_u64(
        &input_value("rule-timeout")?,
        "Timeout override",
    ))?;
    let permission_override = opt_string_from_input(select_value("rule-permission")?);

    let mut payload = Map::new();
    let editing = views.editing_rule.borrow().clone();
    if editing.is_none() {
        payload.insert("id".to_owned(), Value::String(id.trim().to_owned()));
    }
    payload.insert("position".to_owned(), json!(position));
    payload.insert("match_domains".to_owned(), json!(match_domains));
    payload.insert("match_keywords".to_owned(), json!(match_keywords));
    payload.insert("match_mime_types".to_owned(), json!(match_mime_types));
    payload.insert("target_harness".to_owned(), Value::String(target_harness));
    payload.insert("fallback_harnesses".to_owned(), json!(fallback_harnesses));
    payload.insert("timeout_secs".to_owned(), json!(timeout_secs));
    payload.insert("permission_override".to_owned(), json!(permission_override));

    let (method, path, status_msg) = match editing {
        Some(existing) => (
            "PUT",
            format!("/api/router/rules/{existing}"),
            format!("Saved rule '{existing}'."),
        ),
        None => (
            "POST",
            "/api/router/rules".to_owned(),
            format!("Added rule '{}'.", id.trim()),
        ),
    };

    let Some(_) = call(method, &path, Some(Value::Object(payload))).await? else {
        return Ok(());
    };

    reset_rule_form(views)?;
    set_status(&views.rules_status, &status_msg);
    load_rules(views).await
}

async fn load_rules(views: &RouterViews) -> Result<(), JsValue> {
    let Some(reply) = call("GET", "/api/router/rules", None).await? else {
        return Ok(());
    };
    let rules = reply.body.as_array().map(Vec::as_slice).unwrap_or_default();
    let rows = rules
        .iter()
        .map(|item| rule_row(views, item))
        .collect::<Result<Vec<_>, _>>()?;
    fill_table(
        &views.rules_table,
        &[
            "ID",
            "Pos",
            "Target",
            "Fallbacks",
            "Match",
            "Override",
            "Actions",
        ],
        &rows,
    )
}

fn rule_row(views: &RouterViews, item: &Value) -> Result<TableRow, JsValue> {
    let id = field(item, "id");
    let pos = field(item, "position");
    let target = field(item, "target_harness");

    let fallbacks = json_string_array(&item["fallback_harnesses"]);
    let fallbacks_text = if fallbacks.is_empty() {
        "-".to_owned()
    } else {
        fallbacks.join(", ")
    };

    let mut match_parts = Vec::new();
    let domains = json_string_array(&item["match_domains"]);
    if !domains.is_empty() {
        match_parts.push(format!("domains: {}", domains.join(", ")));
    }
    let keywords = json_string_array(&item["match_keywords"]);
    if !keywords.is_empty() {
        match_parts.push(format!("keywords: {}", keywords.join(", ")));
    }
    let mimes = json_string_array(&item["match_mime_types"]);
    if !mimes.is_empty() {
        match_parts.push(format!("mime: {}", mimes.join(", ")));
    }
    let match_text = if match_parts.is_empty() {
        "-".to_owned()
    } else {
        match_parts.join("; ")
    };

    let mut override_parts = Vec::new();
    let timeout = field(item, "timeout_secs");
    if !timeout.is_empty() {
        override_parts.push(format!("{timeout}s"));
    }
    let perm = field(item, "permission_override");
    if !perm.is_empty() {
        override_parts.push(perm);
    }
    let override_text = if override_parts.is_empty() {
        "-".to_owned()
    } else {
        override_parts.join(", ")
    };

    let actions = element_with_class("td", "table-actions", None)?;
    let edit_btn = button("Edit", "btn btn--secondary btn--sm")?;
    let edit_views = views.clone();
    let edit_item = item.clone();
    on_click(&edit_btn, move || {
        report(populate_rule_form(&edit_views, &edit_item));
    })?;
    append(&actions, &edit_btn)?;

    let delete_btn = button("Delete", "btn btn--danger btn--sm")?;
    let del_views = views.clone();
    let del_id = id.clone();
    on_click(&delete_btn, move || {
        let views = del_views.clone();
        let path = format!("/api/router/rules/{del_id}");
        let msg = format!("Deleted rule '{del_id}'.");
        let del_id = del_id.clone();
        spawn_local(async move {
            report(rule_delete(&views, &del_id, &path, &msg).await);
        });
    })?;
    append(&actions, &delete_btn)?;

    Ok(TableRow::new(vec![
        text_cell(&id)?,
        text_cell(&pos)?,
        text_cell(&target)?,
        text_cell(&fallbacks_text)?,
        text_cell(&match_text)?,
        text_cell(&override_text)?,
        actions,
    ]))
}

async fn rule_delete(
    views: &RouterViews,
    id: &str,
    path: &str,
    status_msg: &str,
) -> Result<(), JsValue> {
    clear_error();
    clear_status(&views.rules_status);
    let Some(_) = call("DELETE", path, None).await? else {
        return Ok(());
    };
    if views.editing_rule.borrow().as_deref() == Some(id) {
        reset_rule_form(views)?;
    }
    set_status(&views.rules_status, status_msg);
    load_rules(views).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_csv_list_trims_and_skips_empty_entries() {
        assert_eq!(
            parse_csv_list(" rust, , python ,ts , "),
            vec!["rust", "python", "ts"]
        );
        assert!(parse_csv_list(" , , ").is_empty());
        assert!(parse_csv_list("").is_empty());
    }

    #[test]
    fn parse_lines_list_trims_and_skips_blank_lines() {
        assert_eq!(
            parse_lines_list(" --stdio \n\n --model \n  \n opus "),
            vec!["--stdio", "--model", "opus"]
        );
        assert!(parse_lines_list("\n  \n").is_empty());
    }

    #[test]
    fn parse_env_lines_parses_valid_pairs_and_rejects_malformed() {
        let parsed = parse_env_lines("RUST_LOG=info\n\nTOKEN=abc=123\n").expect("valid env");
        assert_eq!(parsed.get("RUST_LOG").map(String::as_str), Some("info"));
        assert_eq!(parsed.get("TOKEN").map(String::as_str), Some("abc=123"));

        assert!(parse_env_lines("MISSING_EQUALS").is_err());
        assert!(parse_env_lines("=value").is_err());
        assert!(parse_env_lines("   =value").is_err());
    }

    #[test]
    fn format_env_lines_serializes_map_entries() {
        let mut map = Map::new();
        map.insert("A".to_owned(), Value::String("1".to_owned()));
        map.insert("B".to_owned(), Value::String("two".to_owned()));
        assert_eq!(format_env_lines(&map), "A=1\nB=two");
        assert_eq!(format_env_lines(&Map::new()), "");
    }

    #[test]
    fn numeric_parsers_handle_empty_valid_and_invalid_inputs() {
        assert_eq!(parse_optional_u64("", "Timeout"), Ok(None));
        assert_eq!(parse_optional_u64(" 42 ", "Timeout"), Ok(Some(42)));
        assert!(parse_optional_u64("-1", "Timeout").is_err());

        assert_eq!(parse_optional_u32("", "Max"), Ok(None));
        assert_eq!(parse_optional_u32("7", "Max"), Ok(Some(7)));
        assert!(parse_optional_u32("abc", "Max").is_err());

        assert_eq!(parse_required_u64(" 30 ", "Interval"), Ok(30));
        assert!(parse_required_u64("", "Interval").is_err());
        assert!(parse_required_u64("xyz", "Interval").is_err());

        assert_eq!(parse_required_u32("64", "Batch"), Ok(64));
        assert!(parse_required_u32("  ", "Batch").is_err());

        assert_eq!(parse_i32("", "Priority"), Ok(0));
        assert_eq!(parse_i32(" -5 ", "Priority"), Ok(-5));
        assert!(parse_i32("1.5", "Priority").is_err());
    }
}
