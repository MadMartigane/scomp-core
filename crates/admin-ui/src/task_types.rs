//! Admin UI panel for custom async MCP Task Types.

use std::cell::RefCell;
use std::rc::Rc;

use serde_json::{Map, Value};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::spawn_local;
use web_sys::{Element, HtmlInputElement, HtmlTextAreaElement};

use crate::forms::{
    clear_status, run_row_action, set_status, status_banner, typed_checkbox_field,
    typed_input_field, typed_textarea_field, wrap_group_field,
};
use crate::mode::mark_advanced;
use crate::parsers::{opt_trimmed, parse_err, parse_optional_uint};
use crate::{
    TableRow, append, button, call, clear_error, element, element_with_class, field, fill_table,
    on, on_click, report, section, submit_button, text_cell,
};

const ADD_LABEL: &str = "Add task type";
const SAVE_LABEL: &str = "Save task type";

#[derive(Clone)]
struct TaskTypeForm {
    name: HtmlInputElement,
    acp_command: HtmlInputElement,
    ttl_secs: HtmlInputElement,
    enabled: HtmlInputElement,
    description: HtmlTextAreaElement,
    submit: Element,
}

impl TaskTypeForm {
    fn read_values(&self) -> TaskTypeFormValues {
        TaskTypeFormValues {
            name: self.name.value(),
            acp_command: self.acp_command.value(),
            description: self.description.value(),
            ttl_secs: self.ttl_secs.value(),
            enabled: self.enabled.checked(),
        }
    }
}

/// Panel-local handles for the Task Types management section.
#[derive(Clone)]
struct TaskTypesView {
    form: TaskTypeForm,
    table: Element,
    status: Element,
    editing: Rc<RefCell<Option<String>>>,
}

/// Plain form values read from [`TaskTypeForm`] for pure payload construction and unit tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TaskTypeFormValues {
    pub(crate) name: String,
    pub(crate) acp_command: String,
    pub(crate) description: String,
    pub(crate) ttl_secs: String,
    pub(crate) enabled: bool,
}

/// Validates form values and builds a JSON body matching `CreateTaskTypeRequest`
/// (`is_create = true`) or `UpdateTaskTypeRequest` (`is_create = false`).
pub(crate) fn build_task_type_payload(
    values: &TaskTypeFormValues,
    is_create: bool,
) -> Result<Value, String> {
    let description = values.description.trim();
    if description.is_empty() {
        return Err("Description is required.".to_owned());
    }

    let ttl_secs = parse_optional_uint::<u64>(&values.ttl_secs, "TTL override")?;
    if ttl_secs == Some(0) {
        return Err("TTL override must be a positive integer.".to_owned());
    }

    let mut payload = Map::new();
    if is_create {
        payload.insert(
            "name".to_owned(),
            Value::String(values.name.trim().to_owned()),
        );
    }
    payload.insert(
        "acp_command".to_owned(),
        match opt_trimmed(&values.acp_command) {
            Some(command) => Value::String(command),
            None => Value::Null,
        },
    );
    payload.insert(
        "description".to_owned(),
        Value::String(description.to_owned()),
    );
    payload.insert(
        "ttl_secs".to_owned(),
        match ttl_secs {
            Some(secs) => Value::Number(secs.into()),
            None => Value::Null,
        },
    );
    payload.insert("enabled".to_owned(), Value::Bool(values.enabled));

    Ok(Value::Object(payload))
}

/// Mounts the Task Types panel onto `parent` and triggers the initial load.
pub(crate) fn mount(parent: &Element) -> Result<(), JsValue> {
    let panel = section(parent, "Task Types")?;
    let form_el = element_with_class("form", "stack-form", None)?;
    form_el.set_attribute("novalidate", "")?;
    let status = status_banner()?;
    let table = element_with_class("div", "table-wrap", None)?;

    let grid = element_with_class("div", "form-grid", None)?;
    let (name_field, name_input) = typed_input_field(
        "task-type-name",
        "text",
        "Name",
        true,
        "Unique lowercase identifier exposed by guide and task_create (a-z, 0-9, '_', '-'; cannot be renamed after creation).",
    )?;
    name_input.set_attribute("maxlength", "64")?;
    name_input.set_attribute("placeholder", "e.g. review")?;

    let (cmd_field, cmd_input) = typed_input_field(
        "task-type-acp-command",
        "text",
        "ACP command",
        false,
        "Optional slash command prepended to the user question (for example, /review). Leave blank to forward the question verbatim.",
    )?;
    cmd_input.set_attribute("maxlength", "128")?;
    cmd_input.set_attribute("placeholder", "e.g. /review (blank = verbatim)")?;

    let (ttl_field, ttl_input) = typed_input_field(
        "task-type-ttl",
        "number",
        "TTL override (s)",
        false,
        "Optional retention time in seconds after a task finishes. Leave blank to use the server default.",
    )?;
    mark_advanced(&ttl_field)?;
    ttl_input.set_attribute("min", "1")?;
    ttl_input.set_attribute("placeholder", "Server default")?;

    let (enabled_checkbox, enabled_input) =
        typed_checkbox_field("task-type-enabled", "Enabled", true)?;
    let enabled_wrap = wrap_group_field(
        "task-type-enabled",
        "Status",
        &enabled_checkbox,
        "Controls whether this task type appears in guide and tools/list and can be executed by task_create.",
    )?;

    append(&grid, &name_field)?;
    append(&grid, &cmd_field)?;
    append(&grid, &ttl_field)?;
    append(&grid, &enabled_wrap)?;
    append(&form_el, &grid)?;

    let (desc_field, desc_area) = typed_textarea_field(
        "task-type-description",
        "Description",
        "Shown live to MCP clients in guide and task_create to explain when to select this task type (1-512 characters).",
    )?;
    desc_area.set_attribute("required", "")?;
    desc_area.set_attribute("maxlength", "512")?;
    desc_area.set_attribute(
        "placeholder",
        "Describe when MCP clients should use this task type.",
    )?;
    append(&form_el, &desc_field)?;

    let submit = submit_button(ADD_LABEL, "btn btn--primary")?;
    let reset_btn = button("Reset", "btn btn--ghost")?;
    let actions = element_with_class("div", "form-actions", None)?;
    append(&actions, &submit)?;
    append(&actions, &reset_btn)?;
    append(&form_el, &actions)?;

    let view = TaskTypesView {
        form: TaskTypeForm {
            name: name_input,
            acp_command: cmd_input,
            ttl_secs: ttl_input,
            enabled: enabled_input,
            description: desc_area,
            submit,
        },
        table: table.clone(),
        status: status.clone(),
        editing: Rc::new(RefCell::new(None)),
    };

    let reset_view = view.clone();
    on_click(&reset_btn, move || {
        reset_form(&reset_view);
    })?;

    let submit_view = view.clone();
    on(&form_el, "submit", move |event| {
        event.prevent_default();
        let view = submit_view.clone();
        spawn_local(async move {
            report(submit_form(&view).await);
        });
    })?;

    append(&panel, &form_el)?;
    append(&panel, &status)?;
    append(&panel, &table)?;

    spawn_local(async move {
        report(load_task_types(&view).await);
    });
    Ok(())
}

fn reset_form(view: &TaskTypesView) {
    *view.editing.borrow_mut() = None;
    view.form.submit.set_text_content(Some(ADD_LABEL));
    view.form.name.set_disabled(false);
    view.form.name.set_value("");
    view.form.acp_command.set_value("");
    view.form.ttl_secs.set_value("");
    view.form.enabled.set_checked(true);
    view.form.description.set_value("");
}

fn populate_form(view: &TaskTypesView, item: &Value) {
    let name = field(item, "name");
    *view.editing.borrow_mut() = Some(name.clone());
    view.form.submit.set_text_content(Some(SAVE_LABEL));
    view.form.name.set_value(&name);
    view.form.name.set_disabled(true);
    view.form.acp_command.set_value(&field(item, "acp_command"));
    view.form.ttl_secs.set_value(&field(item, "ttl_secs"));
    view.form
        .enabled
        .set_checked(item["enabled"].as_bool().unwrap_or(true));
    view.form.description.set_value(&field(item, "description"));
    clear_status(&view.status);
}

async fn submit_form(view: &TaskTypesView) -> Result<(), JsValue> {
    clear_error();
    clear_status(&view.status);

    let values = view.form.read_values();
    let editing = view.editing.borrow().clone();
    let payload = parse_err(build_task_type_payload(&values, editing.is_none()))?;

    let (method, path, status_msg) = match editing {
        Some(existing) => (
            "PUT",
            format!("/api/task-types/{existing}"),
            format!("Saved task type '{existing}'."),
        ),
        None => (
            "POST",
            "/api/task-types".to_owned(),
            format!("Added task type '{}'.", values.name.trim()),
        ),
    };

    let Some(_) = call(method, &path, Some(payload)).await? else {
        return Ok(());
    };

    reset_form(view);
    set_status(&view.status, &status_msg);
    load_task_types(view).await
}

async fn load_task_types(view: &TaskTypesView) -> Result<(), JsValue> {
    let Some(reply) = call("GET", "/api/task-types", None).await? else {
        return Ok(());
    };
    let items = reply.body.as_array().map(Vec::as_slice).unwrap_or_default();
    let rows = items
        .iter()
        .map(|item| task_type_row(view, item))
        .collect::<Result<Vec<_>, _>>()?;
    fill_table(
        &view.table,
        &[
            "Name",
            "ACP command",
            "Description",
            "TTL",
            "Status",
            "Actions",
        ],
        &rows,
    )
}

fn task_type_row(view: &TaskTypesView, item: &Value) -> Result<TableRow, JsValue> {
    let name = field(item, "name");
    let enabled = item["enabled"].as_bool().unwrap_or(false);

    let acp_raw = field(item, "acp_command");
    let acp_text = if acp_raw.is_empty() {
        "Verbatim"
    } else {
        acp_raw.as_str()
    };

    let ttl_raw = field(item, "ttl_secs");
    let ttl_text = if ttl_raw.is_empty() {
        "Default".to_owned()
    } else {
        format!("{ttl_raw}s")
    };

    let status_cell = element("td", None)?;
    let (badge_class, badge_text) = if enabled {
        ("badge", "Enabled")
    } else {
        ("badge badge--muted", "Disabled")
    };
    append(
        &status_cell,
        &element_with_class("span", badge_class, Some(badge_text))?,
    )?;

    let actions = element_with_class("td", "table-actions", None)?;

    let edit_btn = button("Edit", "btn btn--secondary btn--sm")?;
    let edit_view = view.clone();
    let edit_item = item.clone();
    on_click(&edit_btn, move || {
        populate_form(&edit_view, &edit_item);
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
        let path = format!("/api/task-types/{toggle_name}/{toggle_suffix}");
        let msg = if toggle_suffix == "disable" {
            format!("Disabled task type '{toggle_name}'.")
        } else {
            format!("Enabled task type '{toggle_name}'.")
        };
        let toggle_editing_name = toggle_name.clone();
        spawn_local(async move {
            report(
                run_row_action(
                    &view.status,
                    "POST",
                    &path,
                    &msg,
                    Some((&view.editing, &toggle_editing_name)),
                    || view.form.enabled.set_checked(!enabled),
                    || load_task_types(&view),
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
        let path = format!("/api/task-types/{del_name}");
        let msg = format!("Deleted task type '{del_name}'.");
        let del_name = del_name.clone();
        spawn_local(async move {
            report(
                run_row_action(
                    &view.status,
                    "DELETE",
                    &path,
                    &msg,
                    Some((&view.editing, &del_name)),
                    || reset_form(&view),
                    || load_task_types(&view),
                )
                .await,
            );
        });
    })?;
    append(&actions, &delete_btn)?;

    Ok(TableRow {
        cells: vec![
            text_cell(&name)?,
            text_cell(acp_text)?,
            text_cell(&field(item, "description"))?,
            text_cell(&ttl_text)?,
            status_cell,
            actions,
        ],
        muted: !enabled,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn sample_values() -> TaskTypeFormValues {
        TaskTypeFormValues {
            name: " review ".to_owned(),
            acp_command: " /review ".to_owned(),
            description: " Review a pull request or diff. ".to_owned(),
            ttl_secs: " 120 ".to_owned(),
            enabled: true,
        }
    }

    #[test]
    fn build_payload_create_trims_and_includes_name() {
        let payload = build_task_type_payload(&sample_values(), true).expect("valid payload");
        assert_eq!(
            payload,
            json!({
                "name": "review",
                "acp_command": "/review",
                "description": "Review a pull request or diff.",
                "ttl_secs": 120,
                "enabled": true,
            })
        );
    }

    #[test]
    fn build_payload_blank_optionals_serialize_as_null() {
        let values = TaskTypeFormValues {
            name: "ask".to_owned(),
            acp_command: "   ".to_owned(),
            description: "Answer directly.".to_owned(),
            ttl_secs: "".to_owned(),
            enabled: false,
        };
        let payload = build_task_type_payload(&values, true).expect("valid payload");
        assert_eq!(
            payload,
            json!({
                "name": "ask",
                "acp_command": null,
                "description": "Answer directly.",
                "ttl_secs": null,
                "enabled": false,
            })
        );
    }

    #[test]
    fn build_payload_update_omits_name() {
        let payload = build_task_type_payload(&sample_values(), false).expect("valid payload");
        assert_eq!(
            payload,
            json!({
                "acp_command": "/review",
                "description": "Review a pull request or diff.",
                "ttl_secs": 120,
                "enabled": true,
            })
        );
    }

    #[test]
    fn build_payload_rejects_empty_description_and_invalid_ttl() {
        let mut empty_desc = sample_values();
        empty_desc.description = "   ".to_owned();
        assert_eq!(
            build_task_type_payload(&empty_desc, true),
            Err("Description is required.".to_owned())
        );

        let mut zero_ttl = sample_values();
        zero_ttl.ttl_secs = "0".to_owned();
        assert_eq!(
            build_task_type_payload(&zero_ttl, true),
            Err("TTL override must be a positive integer.".to_owned())
        );

        let mut negative_ttl = sample_values();
        negative_ttl.ttl_secs = "-5".to_owned();
        assert!(build_task_type_payload(&negative_ttl, true).is_err());

        let mut non_numeric_ttl = sample_values();
        non_numeric_ttl.ttl_secs = "abc".to_owned();
        assert!(build_task_type_payload(&non_numeric_ttl, true).is_err());
    }
}
