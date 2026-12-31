//! Shared form controls, status banner, and row-action helpers for Admin UI panels.

use std::cell::RefCell;
use std::future::Future;

use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::{Element, HtmlInputElement, HtmlTextAreaElement};

use crate::{
    append, append_field_header, call, clear_error, element, element_with_class, form_field, input,
};

/// Runs a table-row mutation request, invokes `reset_form` if the targeted row was open for
/// editing, updates the status banner, and reloads the table.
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

pub(crate) fn dom_cast<T: JsCast>(el: Element, kind: &str) -> Result<T, JsValue> {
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
