//! Router Policy panel: form controls, payload builder, and config persistence.

use serde_json::{Value, json};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::spawn_local;
use web_sys::{Element, HtmlInputElement, HtmlSelectElement};

use crate::{
    append, call, clear_error, element_with_class, field, on, report, section, submit_button,
};

use crate::forms::{
    clear_status, set_status, status_banner, typed_checkbox_field, typed_input_field,
    wrap_group_field,
};
use crate::mode::mark_advanced;
use crate::parsers::{json_string_array, opt_trimmed, parse_err, parse_required_uint};

use super::{fieldset, typed_labeled_select, typed_select_element, wrap_select_field};

#[derive(Clone)]
struct PolicyForm {
    strategy: HtmlSelectElement,
    default_harness: HtmlSelectElement,
    reroute: HtmlInputElement,
    classifier_kind: HtmlSelectElement,
    classifier_timeout: HtmlInputElement,
    classifier_endpoint: HtmlInputElement,
    audit_capacity: HtmlInputElement,
    audit_drop: HtmlSelectElement,
    audit_block_timeout: HtmlInputElement,
    audit_batch_size: HtmlInputElement,
    audit_flush_interval: HtmlInputElement,
    sink_tracing: HtmlInputElement,
    sink_sqlite: HtmlInputElement,
}

impl PolicyForm {
    fn read_values(&self) -> PolicyFormValues {
        PolicyFormValues {
            strategy: self.strategy.value(),
            default_harness: self.default_harness.value(),
            allow_conversation_reroute: self.reroute.checked(),
            classifier_kind: self.classifier_kind.value(),
            classifier_timeout: self.classifier_timeout.value(),
            classifier_endpoint: self.classifier_endpoint.value(),
            audit_capacity: self.audit_capacity.value(),
            audit_drop_policy: self.audit_drop.value(),
            audit_block_timeout: self.audit_block_timeout.value(),
            audit_batch_size: self.audit_batch_size.value(),
            audit_flush_interval: self.audit_flush_interval.value(),
            sink_tracing_json: self.sink_tracing.checked(),
            sink_sqlite_batch: self.sink_sqlite.checked(),
        }
    }

    fn apply_config(&self, cfg: &Value) {
        self.strategy.set_value(&field(cfg, "strategy"));
        self.default_harness
            .set_value(&field(cfg, "default_harness"));
        self.reroute
            .set_checked(cfg["allow_conversation_reroute"].as_bool().unwrap_or(false));

        let cls = &cfg["classifier"];
        self.classifier_kind.set_value(&field(cls, "kind"));
        self.classifier_timeout.set_value(&field(cls, "timeout_ms"));
        self.classifier_endpoint.set_value(&field(cls, "endpoint"));

        let audit = &cfg["audit"];
        self.audit_capacity
            .set_value(&field(audit, "channel_capacity"));
        self.audit_drop.set_value(&field(audit, "drop_policy"));
        self.audit_block_timeout
            .set_value(&field(audit, "block_timeout_ms"));
        self.audit_batch_size.set_value(&field(audit, "batch_size"));
        self.audit_flush_interval
            .set_value(&field(audit, "flush_interval_ms"));

        let sinks = json_string_array(&audit["sinks"]);
        self.sink_tracing
            .set_checked(sinks.iter().any(|s| s == "tracing_json"));
        self.sink_sqlite
            .set_checked(sinks.iter().any(|s| s == "sqlite_batch"));
    }
}

/// Panel-local handles for the Router Policy section.
#[derive(Clone)]
pub(super) struct PolicyView {
    form: PolicyForm,
    status: Element,
}

impl PolicyView {
    pub(super) fn default_harness_select(&self) -> HtmlSelectElement {
        self.form.default_harness.clone()
    }
}

/// Plain form values read from [`PolicyForm`] for pure payload construction and unit tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PolicyFormValues {
    pub(crate) strategy: String,
    pub(crate) default_harness: String,
    pub(crate) allow_conversation_reroute: bool,
    pub(crate) classifier_kind: String,
    pub(crate) classifier_timeout: String,
    pub(crate) classifier_endpoint: String,
    pub(crate) audit_capacity: String,
    pub(crate) audit_drop_policy: String,
    pub(crate) audit_block_timeout: String,
    pub(crate) audit_batch_size: String,
    pub(crate) audit_flush_interval: String,
    pub(crate) sink_tracing_json: bool,
    pub(crate) sink_sqlite_batch: bool,
}

/// Validates form values and builds a JSON body matching `UpdateRouterConfigRequest`.
pub(crate) fn build_policy_payload(values: &PolicyFormValues) -> Result<Value, String> {
    let default_harness = opt_trimmed(&values.default_harness);
    let classifier_timeout =
        parse_required_uint::<u64>(&values.classifier_timeout, "Classifier timeout")?;
    let classifier_endpoint = opt_trimmed(&values.classifier_endpoint);

    let channel_capacity = parse_required_uint::<u32>(&values.audit_capacity, "Channel capacity")?;
    let block_timeout_ms =
        parse_required_uint::<u64>(&values.audit_block_timeout, "Block timeout")?;
    let batch_size = parse_required_uint::<u32>(&values.audit_batch_size, "Batch size")?;
    let flush_interval_ms =
        parse_required_uint::<u64>(&values.audit_flush_interval, "Flush interval")?;

    let mut sinks = Vec::new();
    if values.sink_tracing_json {
        sinks.push("tracing_json");
    }
    if values.sink_sqlite_batch {
        sinks.push("sqlite_batch");
    }

    Ok(json!({
        "strategy": values.strategy,
        "default_harness": default_harness,
        "allow_conversation_reroute": values.allow_conversation_reroute,
        "classifier": {
            "kind": values.classifier_kind,
            "timeout_ms": classifier_timeout,
            "endpoint": classifier_endpoint,
        },
        "audit": {
            "channel_capacity": channel_capacity,
            "drop_policy": values.audit_drop_policy,
            "block_timeout_ms": block_timeout_ms,
            "sinks": sinks,
            "batch_size": batch_size,
            "flush_interval_ms": flush_interval_ms,
        }
    }))
}

/// Mounts the Router Policy panel into `parent`.
pub(super) fn mount(parent: &Element) -> Result<PolicyView, JsValue> {
    let panel = section(parent, "Router Policy")?;
    let form_el = element_with_class("form", "stack-form", None)?;
    form_el.set_attribute("novalidate", "")?;
    let status = status_banner()?;

    let core_grid = element_with_class("div", "form-grid", None)?;
    let (strategy_field, strategy_select) = typed_labeled_select(
        "policy-strategy",
        "Strategy",
        &[
            ("capability_first", "capability_first"),
            ("rules_only", "rules_only"),
            ("default_only", "default_only"),
        ],
        true,
        "How the router selects a harness: capability_first matches rules then capabilities, rules_only uses rules and default, default_only always uses the default harness.",
    )?;
    let default_harness_select = typed_select_element("policy-default-harness", &[("", "(none)")])?;
    let default_harness_field = wrap_select_field(
        "policy-default-harness",
        "Default harness",
        &default_harness_select,
        false,
        "Fallback enabled harness used when no routing rule or capability match applies, or when strategy is default_only.",
    )?;

    let (reroute_checkbox, reroute_input) =
        typed_checkbox_field("policy-reroute", "Allow conversation reroute", false)?;
    let reroute_wrap = wrap_group_field(
        "policy-reroute",
        "Conversation reroute",
        &reroute_checkbox,
        "When enabled, subsequent turns in an existing conversation may switch to a different harness instead of staying pinned to the initial one.",
    )?;

    append(&core_grid, &strategy_field)?;
    append(&core_grid, &default_harness_field)?;
    append(&core_grid, &reroute_wrap)?;
    append(&form_el, &core_grid)?;

    let (cls_fieldset, cls_grid) = fieldset("Classifier")?;
    mark_advanced(&cls_fieldset)?;
    let (cls_kind_field, cls_kind_select) = typed_labeled_select(
        "policy-classifier-kind",
        "Kind",
        &[
            ("rules", "rules"),
            ("external_http", "external_http"),
            ("composite", "composite"),
        ],
        true,
        "Classifier backend that tags incoming requests: rules uses local rules, external_http calls an HTTP endpoint, composite combines both.",
    )?;
    let (cls_timeout_field, cls_timeout_input) = typed_input_field(
        "policy-classifier-timeout",
        "number",
        "Timeout (ms)",
        true,
        "Maximum time in milliseconds to wait for the request classifier before falling back.",
    )?;
    cls_timeout_input.set_attribute("min", "1")?;
    cls_timeout_input.set_attribute("value", "500")?;
    let (cls_endpoint_field, cls_endpoint_input) = typed_input_field(
        "policy-classifier-endpoint",
        "text",
        "Endpoint",
        false,
        "HTTP(S) URL of the external classification service; required when Kind is external_http or composite.",
    )?;
    cls_endpoint_input.set_attribute("placeholder", "https://classifier.internal/classify")?;
    append(&cls_grid, &cls_kind_field)?;
    append(&cls_grid, &cls_timeout_field)?;
    append(&cls_grid, &cls_endpoint_field)?;
    append(&form_el, &cls_fieldset)?;

    let (audit_fieldset, audit_grid) = fieldset("Audit")?;
    mark_advanced(&audit_fieldset)?;
    let (cap_field, cap_input) = typed_input_field(
        "policy-audit-capacity",
        "number",
        "Channel capacity",
        true,
        "Maximum number of audit events buffered in memory before the drop policy activates.",
    )?;
    cap_input.set_attribute("min", "1")?;
    cap_input.set_attribute("value", "1024")?;
    let (drop_field, drop_select) = typed_labeled_select(
        "policy-audit-drop",
        "Drop policy",
        &[
            ("drop_newest", "drop_newest"),
            ("block_with_timeout", "block_with_timeout"),
        ],
        true,
        "Backpressure behavior when the audit buffer is full: drop_newest discards new events immediately, block_with_timeout waits up to the block timeout.",
    )?;
    let (block_field, block_input) = typed_input_field(
        "policy-audit-block-timeout",
        "number",
        "Block timeout (ms)",
        true,
        "Maximum milliseconds to wait for audit buffer space when Drop policy is block_with_timeout.",
    )?;
    block_input.set_attribute("min", "1")?;
    block_input.set_attribute("value", "50")?;
    let (batch_field, batch_input) = typed_input_field(
        "policy-audit-batch-size",
        "number",
        "Batch size",
        true,
        "Number of buffered audit events grouped into a single write batch for batched sinks such as sqlite_batch.",
    )?;
    batch_input.set_attribute("min", "1")?;
    batch_input.set_attribute("value", "64")?;
    let (flush_field, flush_input) = typed_input_field(
        "policy-audit-flush-interval",
        "number",
        "Flush interval (ms)",
        true,
        "Maximum milliseconds between periodic flushes of partially filled audit batches.",
    )?;
    flush_input.set_attribute("min", "1")?;
    flush_input.set_attribute("value", "500")?;

    let sinks_group = element_with_class("div", "checkbox-group", None)?;
    let (tracing_box, tracing_input) =
        typed_checkbox_field("policy-sink-tracing", "tracing_json", true)?;
    let (sqlite_box, sqlite_input) =
        typed_checkbox_field("policy-sink-sqlite", "sqlite_batch", false)?;
    append(&sinks_group, &tracing_box)?;
    append(&sinks_group, &sqlite_box)?;
    let sinks_wrap = wrap_group_field(
        "policy-sinks",
        "Sinks",
        &sinks_group,
        "Output destinations for routing audit events: tracing_json logs structured JSON and sqlite_batch persists rows to SQLite (at least one required).",
    )?;
    mark_advanced(&sinks_wrap)?;

    append(&audit_grid, &cap_field)?;
    append(&audit_grid, &drop_field)?;
    append(&audit_grid, &block_field)?;
    append(&audit_grid, &batch_field)?;
    append(&audit_grid, &flush_field)?;
    append(&audit_grid, &sinks_wrap)?;
    append(&form_el, &audit_fieldset)?;

    let actions = element_with_class("div", "form-actions", None)?;
    append(
        &actions,
        &submit_button("Save router policy", "btn btn--primary")?,
    )?;
    append(&form_el, &actions)?;

    let view = PolicyView {
        form: PolicyForm {
            strategy: strategy_select,
            default_harness: default_harness_select,
            reroute: reroute_input,
            classifier_kind: cls_kind_select,
            classifier_timeout: cls_timeout_input,
            classifier_endpoint: cls_endpoint_input,
            audit_capacity: cap_input,
            audit_drop: drop_select,
            audit_block_timeout: block_input,
            audit_batch_size: batch_input,
            audit_flush_interval: flush_input,
            sink_tracing: tracing_input,
            sink_sqlite: sqlite_input,
        },
        status: status.clone(),
    };

    let submit_view = view.clone();
    on(&form_el, "submit", move |event| {
        event.prevent_default();
        let view = submit_view.clone();
        spawn_local(async move {
            report(submit_policy_form(&view).await);
        });
    })?;

    append(&panel, &form_el)?;
    append(&panel, &status)?;
    Ok(view)
}

/// Fetches the singleton router policy configuration and applies it to `view.form`.
pub(super) async fn load_policy(view: &PolicyView) -> Result<(), JsValue> {
    let Some(reply) = call("GET", "/api/router/config", None).await? else {
        return Ok(());
    };
    view.form.apply_config(&reply.body);
    Ok(())
}

async fn submit_policy_form(view: &PolicyView) -> Result<(), JsValue> {
    clear_error();
    clear_status(&view.status);

    let values = view.form.read_values();
    let payload = parse_err(build_policy_payload(&values))?;
    if payload["audit"]["sinks"]
        .as_array()
        .is_some_and(Vec::is_empty)
    {
        return Err(JsValue::from_str("Select at least one audit sink"));
    }

    let Some(_) = call("PUT", "/api/router/config", Some(payload)).await? else {
        return Ok(());
    };
    set_status(&view.status, "Saved router policy.");
    load_policy(view).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_values() -> PolicyFormValues {
        PolicyFormValues {
            strategy: "rules_only".to_owned(),
            default_harness: " primary ".to_owned(),
            allow_conversation_reroute: true,
            classifier_kind: "composite".to_owned(),
            classifier_timeout: "300".to_owned(),
            classifier_endpoint: " https://classifier.internal/classify ".to_owned(),
            audit_capacity: "2048".to_owned(),
            audit_drop_policy: "block_with_timeout".to_owned(),
            audit_block_timeout: "100".to_owned(),
            audit_batch_size: "32".to_owned(),
            audit_flush_interval: "250".to_owned(),
            sink_tracing_json: true,
            sink_sqlite_batch: true,
        }
    }

    #[test]
    fn build_policy_payload_matches_dto_schema() {
        let payload = build_policy_payload(&sample_values()).expect("valid policy payload");
        assert_eq!(
            payload,
            json!({
                "strategy": "rules_only",
                "default_harness": "primary",
                "allow_conversation_reroute": true,
                "classifier": {
                    "kind": "composite",
                    "timeout_ms": 300,
                    "endpoint": "https://classifier.internal/classify",
                },
                "audit": {
                    "channel_capacity": 2048,
                    "drop_policy": "block_with_timeout",
                    "block_timeout_ms": 100,
                    "sinks": ["tracing_json", "sqlite_batch"],
                    "batch_size": 32,
                    "flush_interval_ms": 250,
                }
            })
        );
    }

    #[test]
    fn build_policy_payload_handles_empty_optional_strings_and_sinks() {
        let mut values = sample_values();
        values.default_harness = "  ".to_owned();
        values.classifier_endpoint = String::new();
        values.sink_tracing_json = false;
        values.sink_sqlite_batch = false;

        let payload = build_policy_payload(&values).expect("valid policy payload");
        assert_eq!(payload["default_harness"], Value::Null);
        assert_eq!(payload["classifier"]["endpoint"], Value::Null);
        assert_eq!(payload["audit"]["sinks"], json!([]));
    }

    #[test]
    fn build_policy_payload_rejects_zero_positive_fields() {
        let mut zero_cls = sample_values();
        zero_cls.classifier_timeout = "0".to_owned();
        assert!(build_policy_payload(&zero_cls).is_err());

        let mut zero_cap = sample_values();
        zero_cap.audit_capacity = "0".to_owned();
        assert!(build_policy_payload(&zero_cap).is_err());

        let mut zero_block = sample_values();
        zero_block.audit_block_timeout = "0".to_owned();
        assert!(build_policy_payload(&zero_block).is_err());

        let mut zero_batch = sample_values();
        zero_batch.audit_batch_size = "0".to_owned();
        assert!(build_policy_payload(&zero_batch).is_err());

        let mut zero_flush = sample_values();
        zero_flush.audit_flush_interval = "0".to_owned();
        assert!(build_policy_payload(&zero_flush).is_err());
    }
}
