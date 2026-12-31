//! Admin UI panels for ACP Harnesses, Router Policy, and MCP -> ACP Routing Rules.

mod harnesses;
pub(crate) mod parsers;
mod policy;
mod rules;

use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;

use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::spawn_local;
use web_sys::{Element, HtmlInputElement, HtmlSelectElement, HtmlTextAreaElement};

use crate::{
    append, append_field_header, call, clear_error, element, element_with_class, form_field, input,
    report, section,
};

/// Mounts the three router configuration panels onto `parent` and triggers initial data loads.
pub(crate) fn mount_router_sections(parent: &Element) -> Result<(), JsValue> {
    let harnesses_panel = section(parent, "ACP Harnesses")?;
    let policy_view = policy::mount(parent)?;
    let rules_view = rules::mount(parent)?;

    let policy_select = policy_view.default_harness_select();
    let rule_select = rules_view.target_harness_select();
    let sync_harnesses: harnesses::HarnessSyncFn = Rc::new(move |enabled_names: &[String]| {
        sync_select_options(&policy_select, enabled_names, true)?;
        sync_select_options(&rule_select, enabled_names, false)?;
        Ok(())
    });

    let harnesses_view = harnesses::mount_into(&harnesses_panel, sync_harnesses)?;

    spawn_local(async move {
        report(load_harnesses_then_policy(&harnesses_view, &policy_view).await);
    });
    spawn_local(async move {
        report(rules::load_rules(&rules_view).await);
    });

    Ok(())
}

async fn load_harnesses_then_policy(
    harnesses_view: &harnesses::HarnessesView,
    policy_view: &policy::PolicyView,
) -> Result<(), JsValue> {
    harnesses::load_harness_options(harnesses_view).await?;
    harnesses::load_harnesses(harnesses_view).await?;
    policy::load_policy(policy_view).await
}

/// Runs a table-row mutation request, resets the edit form if the targeted row was open for editing,
/// updates the status banner, and reloads the table.
pub(crate) async fn run_row_action<F, Fut>(
    status_banner: &Element,
    method: &str,
    path: &str,
    status_msg: &str,
    editing_target: Option<(&RefCell<Option<String>>, &str)>,
    reset_form: impl FnOnce(),
    reload: F,
) -> Result<(), JsValue>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<(), JsValue>>,
{
    clear_error();
    clear_status(status_banner);
    let Some(_) = call(method, path, None).await? else {
        return Ok(());
    };
    if let Some((editing, target_id)) = editing_target
        && editing.borrow().as_deref() == Some(target_id)
    {
        reset_form();
    }
    set_status(status_banner, status_msg);
    reload().await
}

// ---- Shared DOM helpers ----

pub(crate) fn status_banner() -> Result<Element, JsValue> {
    let banner = element_with_class("p", "status-banner", None)?;
    banner.set_attribute("role", "status")?;
    banner.set_attribute("aria-live", "polite")?;
    Ok(banner)
}

pub(crate) fn set_status(banner: &Element, message: &str) {
    banner.set_text_content(Some(message));
}

pub(crate) fn clear_status(banner: &Element) {
    banner.set_text_content(None);
}

fn dom_cast<T: JsCast>(el: Element, kind: &str) -> Result<T, JsValue> {
    el.dyn_into::<T>()
        .map_err(|_| JsValue::from_str(&format!("expected {kind} element")))
}

pub(crate) fn typed_input_field(
    id: &str,
    kind: &str,
    label_text: &str,
    required: bool,
    help_text: &str,
) -> Result<(Element, HtmlInputElement), JsValue> {
    let (wrapper, field_el) = form_field(id, kind, label_text, required, Some(help_text))?;
    let input_el = dom_cast::<HtmlInputElement>(field_el, "input")?;
    Ok((wrapper, input_el))
}

pub(crate) fn typed_textarea_field(
    id: &str,
    label_text: &str,
    help_text: &str,
) -> Result<(Element, HtmlTextAreaElement), JsValue> {
    let wrapper = element_with_class("div", "field", None)?;
    append_field_header(&wrapper, id, label_text, true, Some(help_text))?;
    let area_el = element_with_class("textarea", "textarea", None)?;
    area_el.set_id(id);
    let area = dom_cast::<HtmlTextAreaElement>(area_el, "textarea")?;
    append(&wrapper, &area)?;
    Ok((wrapper, area))
}

pub(super) fn typed_select_element(
    id: &str,
    options: &[(&str, &str)],
) -> Result<HtmlSelectElement, JsValue> {
    let select_el = element_with_class("select", "select", None)?;
    select_el.set_id(id);
    let select = dom_cast::<HtmlSelectElement>(select_el, "select")?;
    for (value, label) in options {
        let opt = element("option", Some(label))?;
        opt.set_attribute("value", value)?;
        append(&select, &opt)?;
    }
    Ok(select)
}

pub(super) fn wrap_select_field(
    id: &str,
    label_text: &str,
    select: &HtmlSelectElement,
    required: bool,
    help_text: &str,
) -> Result<Element, JsValue> {
    let wrapper = element_with_class("div", "field", None)?;
    append_field_header(&wrapper, id, label_text, true, Some(help_text))?;
    if required {
        select.set_attribute("required", "")?;
    }
    append(&wrapper, select)?;
    Ok(wrapper)
}

pub(super) fn typed_labeled_select(
    id: &str,
    label_text: &str,
    options: &[(&str, &str)],
    required: bool,
    help_text: &str,
) -> Result<(Element, HtmlSelectElement), JsValue> {
    let select = typed_select_element(id, options)?;
    let wrapper = wrap_select_field(id, label_text, &select, required, help_text)?;
    Ok((wrapper, select))
}

pub(super) fn permission_select(
    id: &str,
    label_text: &str,
    help_text: &str,
) -> Result<(Element, HtmlSelectElement), JsValue> {
    typed_labeled_select(
        id,
        label_text,
        &[("", "Inherit"), ("reject", "reject"), ("allow", "allow")],
        false,
        help_text,
    )
}

pub(crate) fn wrap_group_field(
    id: &str,
    label_text: &str,
    control: &Element,
    help_text: &str,
) -> Result<Element, JsValue> {
    let wrapper = element_with_class("div", "field", None)?;
    append_field_header(&wrapper, id, label_text, false, Some(help_text))?;
    append(&wrapper, control)?;
    Ok(wrapper)
}

pub(crate) fn typed_checkbox_field(
    id: &str,
    label_text: &str,
    checked: bool,
) -> Result<(Element, HtmlInputElement), JsValue> {
    let wrapper = element_with_class("label", "checkbox-field", None)?;
    wrapper.set_attribute("for", id)?;
    let box_el = dom_cast::<HtmlInputElement>(input(id, "checkbox")?, "checkbox")?;
    box_el.set_checked(checked);
    let text = element("span", Some(label_text))?;
    append(&wrapper, &box_el)?;
    append(&wrapper, &text)?;
    Ok((wrapper, box_el))
}

pub(super) fn fieldset(legend_text: &str) -> Result<(Element, Element), JsValue> {
    let group = element_with_class("fieldset", "form-fieldset", None)?;
    let legend = element_with_class("legend", "form-legend", Some(legend_text))?;
    let grid = element_with_class("div", "form-grid", None)?;
    append(&group, &legend)?;
    append(&group, &grid)?;
    Ok((group, grid))
}

fn sync_select_options(
    select: &HtmlSelectElement,
    names: &[String],
    include_none: bool,
) -> Result<(), JsValue> {
    let current = select.value();

    select.set_text_content(None);
    if include_none {
        let none_opt = element("option", Some("(none)"))?;
        none_opt.set_attribute("value", "")?;
        append(select, &none_opt)?;
    } else if names.is_empty() {
        let empty_opt = element("option", Some("(no enabled harnesses)"))?;
        empty_opt.set_attribute("value", "")?;
        append(select, &empty_opt)?;
    }

    for name in names {
        let opt = element("option", Some(name))?;
        opt.set_attribute("value", name)?;
        append(select, &opt)?;
    }

    if !current.is_empty() && names.iter().any(|n| n == &current) {
        select.set_value(&current);
    } else if include_none {
        select.set_value("");
    } else if let Some(first) = names.first() {
        select.set_value(first);
    }
    Ok(())
}
