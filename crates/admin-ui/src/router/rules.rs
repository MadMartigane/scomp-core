//! MCP Tools & ACP Routing Rules panel: form controls, payload builder, and unified table.

use std::cell::RefCell;
use std::rc::Rc;

use serde_json::{Map, Value, json};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::spawn_local;
use web_sys::{Element, HtmlInputElement, HtmlSelectElement};

use crate::{
    TableRow, append, button, call, clear_error, element, element_with_class, field, fill_table,
    on, on_click, report, section, submit_button, text_cell,
};

use crate::forms::{clear_status, run_row_action, set_status, status_banner, typed_input_field};
use crate::mode::mark_advanced;
use crate::parsers::{
    json_string_array, opt_trimmed, parse_csv_list, parse_err, parse_optional_uint,
    parse_signed_or_zero,
};

use super::{permission_select, typed_select_element, wrap_select_field};

#[derive(Clone)]
struct RuleForm {
    id: HtmlInputElement,
    position: HtmlInputElement,
    target_harness: HtmlSelectElement,
    fallbacks: HtmlInputElement,
    domains: HtmlInputElement,
    keywords: HtmlInputElement,
    mime_types: HtmlInputElement,
    timeout: HtmlInputElement,
    permission: HtmlSelectElement,
    submit: Element,
}

impl RuleForm {
    fn read_values(&self) -> RuleFormValues {
        RuleFormValues {
            id: self.id.value(),
            position: self.position.value(),
            target_harness: self.target_harness.value(),
            fallback_harnesses: self.fallbacks.value(),
            match_domains: self.domains.value(),
            match_keywords: self.keywords.value(),
            match_mime_types: self.mime_types.value(),
            timeout_secs: self.timeout.value(),
            permission_override: self.permission.value(),
        }
    }
}

/// Panel-local handles for the MCP Tools & ACP Routing Rules section.
#[derive(Clone)]
pub(super) struct RulesView {
    form: RuleForm,
    table: Element,
    status: Element,
    editing: Rc<RefCell<Option<String>>>,
}

impl RulesView {
    pub(super) fn target_harness_select(&self) -> HtmlSelectElement {
        self.form.target_harness.clone()
    }
}

/// Plain form values read from [`RuleForm`] for pure payload construction and unit tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RuleFormValues {
    pub(crate) id: String,
    pub(crate) position: String,
    pub(crate) target_harness: String,
    pub(crate) fallback_harnesses: String,
    pub(crate) match_domains: String,
    pub(crate) match_keywords: String,
    pub(crate) match_mime_types: String,
    pub(crate) timeout_secs: String,
    pub(crate) permission_override: String,
}

/// Validates form values and builds a JSON body matching `CreateRuleRequest` (`is_create = true`)
/// or `UpdateRuleRequest` (`is_create = false`).
pub(crate) fn build_rule_payload(
    values: &RuleFormValues,
    is_create: bool,
) -> Result<Value, String> {
    let position = parse_signed_or_zero::<i64>(&values.position, "Position")?;
    let fallback_harnesses = parse_csv_list(&values.fallback_harnesses);
    let match_domains = parse_csv_list(&values.match_domains);
    let match_keywords = parse_csv_list(&values.match_keywords);
    let match_mime_types = parse_csv_list(&values.match_mime_types);
    let timeout_secs = parse_optional_uint::<u64>(&values.timeout_secs, "Timeout override")?;
    let permission_override = opt_trimmed(&values.permission_override);

    let mut payload = Map::new();
    if is_create {
        payload.insert("id".to_owned(), Value::String(values.id.trim().to_owned()));
    }
    payload.insert("position".to_owned(), json!(position));
    payload.insert("match_domains".to_owned(), json!(match_domains));
    payload.insert("match_keywords".to_owned(), json!(match_keywords));
    payload.insert("match_mime_types".to_owned(), json!(match_mime_types));
    payload.insert(
        "target_harness".to_owned(),
        Value::String(values.target_harness.clone()),
    );
    payload.insert("fallback_harnesses".to_owned(), json!(fallback_harnesses));
    payload.insert("timeout_secs".to_owned(), json!(timeout_secs));
    payload.insert("permission_override".to_owned(), json!(permission_override));

    Ok(Value::Object(payload))
}

/// Mounts the MCP Tools & ACP Routing Rules panel into `parent`.
pub(super) fn mount(parent: &Element) -> Result<RulesView, JsValue> {
    let panel = section(parent, "MCP Tools & ACP Routing Rules")?;
    let form_el = element_with_class("form", "stack-form", None)?;
    form_el.set_attribute("novalidate", "")?;
    let status = status_banner()?;
    let table = element_with_class("div", "table-wrap", None)?;

    let grid = element_with_class("div", "form-grid", None)?;
    let (id_field, id_input) = typed_input_field(
        "rule-id",
        "text",
        "Rule ID",
        true,
        "Unique identifier for this personal routing rule (cannot be renamed after creation).",
    )?;
    id_input.set_attribute("maxlength", "64")?;
    id_input.set_attribute("placeholder", "e.g. rust-refactor")?;
    let (pos_field, pos_input) = typed_input_field(
        "rule-position",
        "number",
        "Position",
        true,
        "Evaluation order for this rule; lower numbers are evaluated earlier when matching incoming MCP requests.",
    )?;
    pos_input.set_attribute("value", "0")?;
    let target_select = typed_select_element("rule-target", &[])?;
    let target_field = wrap_select_field(
        "rule-target",
        "Target harness",
        &target_select,
        true,
        "Primary enabled ACP harness that receives requests matching this rule.",
    )?;
    let (fallbacks_field, fallbacks_input) = typed_input_field(
        "rule-fallbacks",
        "text",
        "Fallback harnesses (comma-separated)",
        false,
        "Optional comma-separated backup harness names tried in order if the target harness is unavailable or unhealthy.",
    )?;
    mark_advanced(&fallbacks_field)?;
    let (domains_field, domains_input) = typed_input_field(
        "rule-domains",
        "text",
        "Match domains (comma-separated)",
        false,
        "Comma-separated classified request domains that trigger this rule; leave blank to match any domain.",
    )?;
    mark_advanced(&domains_field)?;
    let (keywords_field, keywords_input) = typed_input_field(
        "rule-keywords",
        "text",
        "Match keywords (comma-separated)",
        false,
        "Comma-separated keywords matched against incoming request content; leave blank to ignore keywords.",
    )?;
    mark_advanced(&keywords_field)?;
    let (mime_field, mime_input) = typed_input_field(
        "rule-mime-types",
        "text",
        "Match MIME types (comma-separated)",
        false,
        "Comma-separated attachment or content MIME types (for example, text/rust) that trigger this rule; leave blank to match any type.",
    )?;
    mark_advanced(&mime_field)?;
    let (timeout_field, timeout_input) = typed_input_field(
        "rule-timeout",
        "number",
        "Timeout override (s)",
        false,
        "Optional turn timeout in seconds that overrides the target harness timeout for requests matching this rule.",
    )?;
    mark_advanced(&timeout_field)?;
    timeout_input.set_attribute("min", "1")?;
    let (perm_field, perm_select) = permission_select(
        "rule-permission",
        "Permission override",
        "Optional ACP permission policy for matching requests: Inherit uses the harness default, reject denies, allow approves.",
    )?;
    mark_advanced(&perm_field)?;

    append(&grid, &id_field)?;
    append(&grid, &pos_field)?;
    append(&grid, &target_field)?;
    append(&grid, &fallbacks_field)?;
    append(&grid, &domains_field)?;
    append(&grid, &keywords_field)?;
    append(&grid, &mime_field)?;
    append(&grid, &timeout_field)?;
    append(&grid, &perm_field)?;
    append(&form_el, &grid)?;

    let submit = submit_button("Add rule", "btn btn--primary")?;
    let reset_btn = button("Reset", "btn btn--ghost")?;
    let actions = element_with_class("div", "form-actions", None)?;
    append(&actions, &submit)?;
    append(&actions, &reset_btn)?;
    append(&form_el, &actions)?;

    let view = RulesView {
        form: RuleForm {
            id: id_input,
            position: pos_input,
            target_harness: target_select,
            fallbacks: fallbacks_input,
            domains: domains_input,
            keywords: keywords_input,
            mime_types: mime_input,
            timeout: timeout_input,
            permission: perm_select,
            submit,
        },
        table: table.clone(),
        status: status.clone(),
        editing: Rc::new(RefCell::new(None)),
    };

    let reset_view = view.clone();
    on_click(&reset_btn, move || {
        reset_rule_form(&reset_view);
    })?;

    let submit_view = view.clone();
    on(&form_el, "submit", move |event| {
        event.prevent_default();
        let view = submit_view.clone();
        spawn_local(async move {
            report(submit_rule_form(&view).await);
        });
    })?;

    append(&panel, &form_el)?;
    append(&panel, &status)?;
    append(&panel, &table)?;
    Ok(view)
}

fn reset_rule_form(view: &RulesView) {
    *view.editing.borrow_mut() = None;
    view.form.submit.set_text_content(Some("Add rule"));
    view.form.id.set_disabled(false);
    view.form.id.set_value("");
    view.form.position.set_value("0");
    view.form.fallbacks.set_value("");
    view.form.domains.set_value("");
    view.form.keywords.set_value("");
    view.form.mime_types.set_value("");
    view.form.timeout.set_value("");
    view.form.permission.set_value("");
}

fn populate_rule_form(view: &RulesView, item: &Value) {
    let id = field(item, "id");
    *view.editing.borrow_mut() = Some(id.clone());
    view.form.submit.set_text_content(Some("Save rule"));
    view.form.id.set_value(&id);
    view.form.id.set_disabled(true);
    view.form.position.set_value(&field(item, "position"));
    view.form
        .target_harness
        .set_value(&field(item, "target_harness"));
    view.form
        .fallbacks
        .set_value(&json_string_array(&item["fallback_harnesses"]).join(", "));
    view.form
        .domains
        .set_value(&json_string_array(&item["match_domains"]).join(", "));
    view.form
        .keywords
        .set_value(&json_string_array(&item["match_keywords"]).join(", "));
    view.form
        .mime_types
        .set_value(&json_string_array(&item["match_mime_types"]).join(", "));
    view.form.timeout.set_value(&field(item, "timeout_secs"));
    view.form
        .permission
        .set_value(&field(item, "permission_override"));
    clear_status(&view.status);
}

async fn submit_rule_form(view: &RulesView) -> Result<(), JsValue> {
    clear_error();
    clear_status(&view.status);

    let values = view.form.read_values();
    let editing = view.editing.borrow().clone();
    let payload = parse_err(build_rule_payload(&values, editing.is_none()))?;

    let (method, path, status_msg) = match editing {
        Some(existing) => (
            "PUT",
            format!("/api/router/rules/{existing}"),
            format!("Saved rule '{existing}'."),
        ),
        None => (
            "POST",
            "/api/router/rules".to_owned(),
            format!("Added rule '{}'.", values.id.trim()),
        ),
    };

    let Some(_) = call(method, &path, Some(payload)).await? else {
        return Ok(());
    };

    reset_rule_form(view);
    set_status(&view.status, &status_msg);
    load_rules(view).await
}

/// Returns the CSS class list and label for a rule's `execution_mode` badge.
fn execution_badge(execution_mode: &str) -> (&'static str, &'static str) {
    if execution_mode == "mcp_direct" {
        ("badge", "MCP Direct")
    } else {
        ("badge badge--muted", "ACP Route")
    }
}

/// Formats the target column, showing direct in-process execution for `mcp_direct` procedures.
fn format_rule_target(execution_mode: &str, target_harness: &str) -> String {
    if target_harness.is_empty() && execution_mode == "mcp_direct" {
        "Direct (in-process)".to_owned()
    } else if target_harness.is_empty() {
        "-".to_owned()
    } else {
        target_harness.to_owned()
    }
}

/// Fetches all routing rules and populates `view.table`.
pub(super) async fn load_rules(view: &RulesView) -> Result<(), JsValue> {
    let Some(reply) = call("GET", "/api/router/rules", None).await? else {
        return Ok(());
    };
    let rules = reply.body.as_array().map(Vec::as_slice).unwrap_or_default();
    let rows = rules
        .iter()
        .map(|item| rule_row(view, item))
        .collect::<Result<Vec<_>, _>>()?;
    fill_table(
        &view.table,
        &[
            "ID",
            "Origin",
            "Execution",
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

fn rule_row(view: &RulesView, item: &Value) -> Result<TableRow, JsValue> {
    let id = field(item, "id");
    let origin = field(item, "origin");
    let is_system = origin == "system";
    let origin_label = if is_system { "System" } else { "Personal" };
    let execution_mode = field(item, "execution_mode");
    let execution_cell = element("td", None)?;
    let (badge_class, badge_text) = execution_badge(&execution_mode);
    append(
        &execution_cell,
        &element_with_class("span", badge_class, Some(badge_text))?,
    )?;
    let pos = field(item, "position");
    let target = field(item, "target_harness");
    let target_text = format_rule_target(&execution_mode, &target);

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
    if is_system {
        let ro_label = element_with_class("span", "muted", Some("Read-only"))?;
        append(&actions, &ro_label)?;
    } else {
        let edit_btn = button("Edit", "btn btn--secondary btn--sm")?;
        let edit_view = view.clone();
        let edit_item = item.clone();
        on_click(&edit_btn, move || {
            populate_rule_form(&edit_view, &edit_item);
        })?;
        append(&actions, &edit_btn)?;

        let delete_btn = button("Delete", "btn btn--danger btn--sm")?;
        let del_view = view.clone();
        let del_id = id.clone();
        on_click(&delete_btn, move || {
            let view = del_view.clone();
            let path = format!("/api/router/rules/{del_id}");
            let msg = format!("Deleted rule '{del_id}'.");
            let del_id = del_id.clone();
            spawn_local(async move {
                report(
                    run_row_action(
                        &view.status,
                        "DELETE",
                        &path,
                        &msg,
                        Some((&view.editing, &del_id)),
                        || reset_rule_form(&view),
                        || load_rules(&view),
                    )
                    .await,
                );
            });
        })?;
        append(&actions, &delete_btn)?;
    }

    Ok(TableRow::new(vec![
        text_cell(&id)?,
        text_cell(origin_label)?,
        execution_cell,
        text_cell(&pos)?,
        text_cell(&target_text)?,
        text_cell(&fallbacks_text)?,
        text_cell(&match_text)?,
        text_cell(&override_text)?,
        actions,
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_values() -> RuleFormValues {
        RuleFormValues {
            id: " code-rule ".to_owned(),
            position: "1".to_owned(),
            target_harness: "primary".to_owned(),
            fallback_harnesses: "backup, fallback-2".to_owned(),
            match_domains: "code, review".to_owned(),
            match_keywords: "refactor".to_owned(),
            match_mime_types: "text/rust".to_owned(),
            timeout_secs: "90".to_owned(),
            permission_override: "allow".to_owned(),
        }
    }

    #[test]
    fn build_rule_payload_for_create_matches_dto_schema() {
        let payload =
            build_rule_payload(&sample_values(), true).expect("valid create rule payload");
        assert_eq!(
            payload,
            json!({
                "id": "code-rule",
                "position": 1,
                "match_domains": ["code", "review"],
                "match_keywords": ["refactor"],
                "match_mime_types": ["text/rust"],
                "target_harness": "primary",
                "fallback_harnesses": ["backup", "fallback-2"],
                "timeout_secs": 90,
                "permission_override": "allow",
            })
        );
    }

    #[test]
    fn build_rule_payload_for_update_omits_id_and_handles_defaults() {
        let mut values = sample_values();
        values.position = "  ".to_owned();
        values.timeout_secs = String::new();
        values.permission_override = String::new();
        values.fallback_harnesses = String::new();

        let payload = build_rule_payload(&values, false).expect("valid update rule payload");
        assert!(payload.get("id").is_none());
        assert_eq!(payload["position"], 0);
        assert_eq!(payload["fallback_harnesses"], json!([]));
        assert_eq!(payload["timeout_secs"], Value::Null);
        assert_eq!(payload["permission_override"], Value::Null);
    }

    #[test]
    fn build_rule_payload_rejects_invalid_numeric_fields() {
        let mut bad_pos = sample_values();
        bad_pos.position = "1.5".to_owned();
        assert!(build_rule_payload(&bad_pos, true).is_err());

        let mut bad_timeout = sample_values();
        bad_timeout.timeout_secs = "-3".to_owned();
        assert!(build_rule_payload(&bad_timeout, false).is_err());
    }

    #[test]
    fn execution_badge_maps_direct_and_acp_modes() {
        assert_eq!(execution_badge("mcp_direct"), ("badge", "MCP Direct"));
        assert_eq!(
            execution_badge("acp_route"),
            ("badge badge--muted", "ACP Route")
        );
        assert_eq!(execution_badge(""), ("badge badge--muted", "ACP Route"));
        assert_eq!(
            execution_badge("unknown"),
            ("badge badge--muted", "ACP Route")
        );
    }

    #[test]
    fn format_rule_target_handles_nullable_and_explicit_targets() {
        assert_eq!(format_rule_target("mcp_direct", ""), "Direct (in-process)");
        assert_eq!(format_rule_target("acp_route", ""), "-");
        assert_eq!(format_rule_target("", ""), "-");
        assert_eq!(format_rule_target("acp_route", "primary"), "primary");
        assert_eq!(format_rule_target("mcp_direct", "primary"), "primary");
    }
}
