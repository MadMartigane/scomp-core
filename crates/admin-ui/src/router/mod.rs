//! Admin UI panels for ACP Harnesses, Router Policy, and MCP -> ACP Routing Rules.

pub(crate) mod harnesses;
mod policy;
mod rules;

use std::rc::Rc;

use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::spawn_local;
use web_sys::{Element, HtmlSelectElement};

use crate::forms::dom_cast;
use crate::{append, append_field_header, element, element_with_class, report, section};

/// Mounts the three router configuration panels onto `parent` and triggers initial data loads.
///
/// `on_harnesses_changed` receives the parsed configured rows pushed through the
/// harnesses sync funnel on mount and after explicit admin CRUD (never on
/// unrelated poll ticks).
pub(crate) fn mount_router_sections(
    parent: &Element,
    on_harnesses_changed: harnesses::HarnessesChangedFn,
) -> Result<(), JsValue> {
    let harnesses_panel = section(parent, "ACP Harnesses")?;
    let policy_view = policy::mount(parent)?;
    let rules_view = rules::mount(parent)?;

    let policy_select = policy_view.default_harness_select();
    let rule_select = rules_view.target_harness_select();
    let sync_harnesses: harnesses::HarnessSyncFn =
        Rc::new(move |payload: &harnesses::HarnessSyncPayload| {
            sync_select_options(&policy_select, &payload.enabled_names, true)?;
            sync_select_options(&rule_select, &payload.enabled_names, false)?;
            on_harnesses_changed(&payload.rows);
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

// ---- Router-local DOM helpers ----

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
