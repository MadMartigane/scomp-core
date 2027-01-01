//! Admin single page of Scomp Core: plain `web-sys`, no framework.
//!
//! All text goes through `set_text_content`; the page carries no inline script or style.

use serde_json::{Value, json};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{Document, Element, Event, Request, RequestInit, Response};

mod forms;
mod mode;
mod nav;
mod parsers;
mod router;
mod runtime_status;
mod task_types;

const STATUS_NO_CONTENT: u16 = 204;
const STATUS_UNAUTHORIZED: u16 = 401;
const STATUS_SERVICE_UNAVAILABLE: u16 = 503;
const ERROR_ELEMENT_ID: &str = "error";
const SECRET_NOTICE: &str = "Copy this token now: it will not be shown again.";
const COPY_LABEL: &str = "Copy";
const COPIED_LABEL: &str = "Copied";
const CLIPBOARD_UNAVAILABLE: &str =
    "Clipboard unavailable in this browser context; select the token manually.";
const CLIPBOARD_COPY_FAILED: &str = "Failed to copy token to clipboard; select the token manually.";
const INVALID_PASSWORD: &str = "Invalid password";
const PASSWORD_NOT_CONFIGURED: &str = "Admin password not configured: run scomp-core hash-password";

/// Status code and parsed JSON body (`Null` when the body is empty).
pub(crate) struct Reply {
    status: u16,
    pub(crate) body: Value,
}

impl Reply {
    fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// The `{"error": ...}` message of the server, or a generic one.
    fn error_message(&self) -> String {
        let message = self.body["error"].as_str().unwrap_or("unexpected response");
        format!("Request failed ({}): {message}", self.status)
    }
}

pub(crate) struct TableRow {
    cells: Vec<Element>,
    pub(crate) muted: bool,
}

impl TableRow {
    pub(crate) fn new(cells: Vec<Element>) -> Self {
        Self {
            cells,
            muted: false,
        }
    }
}

/// Elements of the token section that handlers need to refresh.
#[derive(Clone)]
struct TokensView {
    table: Element,
    secret: Element,
}

/// How a token action updates the one-time secret panel after succeeding.
#[derive(Clone, Copy)]
enum SecretPanelAction {
    Show,
    Clear,
    Preserve,
}

#[wasm_bindgen(start)]
pub fn start() -> Result<(), JsValue> {
    spawn_local(async {
        report(show_initial_view().await);
    });
    Ok(())
}

/// Human-readable text of a `JsValue` error, shared by `report` and the
/// section-local Runtime Status banner (which must not use global `report`).
pub(crate) fn error_message(error: &JsValue) -> String {
    error
        .as_string()
        .unwrap_or_else(|| format!("unexpected error: {error:?}"))
}

pub(crate) fn report(result: Result<(), JsValue>) {
    let Err(error) = result else { return };
    let message = error_message(&error);
    web_sys::console::error_1(&JsValue::from_str(&message));
    let shown = document()
        .ok()
        .and_then(|document| document.get_element_by_id(ERROR_ELEMENT_ID));
    if let Some(element) = shown {
        element.set_text_content(Some(&message));
    }
}

pub(crate) fn document() -> Result<Document, JsValue> {
    web_sys::window()
        .and_then(|window| window.document())
        .ok_or_else(|| JsValue::from_str("no document available"))
}

fn app_root() -> Result<Element, JsValue> {
    document()?
        .get_element_by_id("app")
        .ok_or_else(|| JsValue::from_str("missing #app element"))
}

// ---- HTTP ----

async fn fetch_json(method: &str, path: &str, body: Option<Value>) -> Result<Reply, JsValue> {
    let init = RequestInit::new();
    init.set_method(method);
    if let Some(body) = &body {
        init.set_body(&JsValue::from_str(&body.to_string()));
    }
    let request = Request::new_with_str_and_init(path, &init)?;
    if body.is_some() {
        request.headers().set("Content-Type", "application/json")?;
    }
    let window = web_sys::window().ok_or_else(|| JsValue::from_str("no window available"))?;
    let response: Response = JsFuture::from(window.fetch_with_request(&request))
        .await?
        .dyn_into()?;
    let text = JsFuture::from(response.text()?)
        .await?
        .as_string()
        .unwrap_or_default();
    Ok(Reply {
        status: response.status(),
        body: serde_json::from_str(&text).unwrap_or(Value::Null),
    })
}

/// Calls an authenticated route; a 401 renders the login view and yields `None`,
/// any other failure status is an error.
pub(crate) async fn call(
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Result<Option<Reply>, JsValue> {
    let reply = fetch_json(method, path, body).await?;
    if reply.status == STATUS_UNAUTHORIZED {
        render_login()?;
        return Ok(None);
    }
    if !reply.is_success() {
        return Err(JsValue::from_str(&reply.error_message()));
    }
    Ok(Some(reply))
}

// ---- DOM helpers ----

pub(crate) fn element(tag: &str, text: Option<&str>) -> Result<Element, JsValue> {
    let created = document()?.create_element(tag)?;
    created.set_text_content(text);
    Ok(created)
}

pub(crate) fn element_with_class(
    tag: &str,
    class: &str,
    text: Option<&str>,
) -> Result<Element, JsValue> {
    let created = element(tag, text)?;
    created.set_class_name(class);
    Ok(created)
}

pub(crate) fn button(label: &str, class: &str) -> Result<Element, JsValue> {
    let created = element_with_class("button", class, Some(label))?;
    created.set_attribute("type", "button")?;
    Ok(created)
}

pub(crate) fn submit_button(label: &str, class: &str) -> Result<Element, JsValue> {
    let created = element_with_class("button", class, Some(label))?;
    created.set_attribute("type", "submit")?;
    Ok(created)
}

pub(crate) fn on(
    target: &Element,
    event: &str,
    handler: impl FnMut(Event) + 'static,
) -> Result<(), JsValue> {
    let closure = Closure::<dyn FnMut(Event)>::new(handler);
    target.add_event_listener_with_callback(event, closure.as_ref().unchecked_ref())?;
    closure.forget();
    Ok(())
}

pub(crate) fn on_click(
    target: &Element,
    mut action: impl FnMut() + 'static,
) -> Result<(), JsValue> {
    on(target, "click", move |_| action())
}

/// Collects the descendant elements of `root` matching `selector`.
///
/// Per DOM spec `query_selector_all` returns a static list of descendants
/// only — never the context element itself — so collecting the matches before
/// mutating attributes preserves behavior.
pub(crate) fn elements(root: &Element, selector: &str) -> Result<Vec<Element>, JsValue> {
    let list = root.query_selector_all(selector)?;
    let mut collected = Vec::new();
    for index in 0..list.length() {
        let Some(node) = list.get(index) else {
            continue;
        };
        let Some(element) = node.dyn_ref::<Element>() else {
            continue;
        };
        collected.push(element.clone());
    }
    Ok(collected)
}

// Class helpers work on the class attribute string directly: `class_list`
// would require the `DomTokenList` web-sys feature, which is intentionally
// not enabled. Existing classes are always preserved.

/// Whether `element` carries `class`.
pub(crate) fn has_class(element: &Element, class: &str) -> bool {
    element
        .class_name()
        .split_whitespace()
        .any(|candidate| candidate == class)
}

/// Appends `class` to `element`'s class attribute, preserving existing
/// classes; idempotent.
pub(crate) fn add_class(element: &Element, class: &str) {
    if has_class(element, class) {
        return;
    }
    let classes = element.class_name();
    let merged = if classes.is_empty() {
        class.to_owned()
    } else {
        format!("{classes} {class}")
    };
    element.set_class_name(&merged);
}

/// Removes `class` from `element`'s class attribute, preserving the rest.
pub(crate) fn remove_class(element: &Element, class: &str) {
    let classes = element.class_name();
    let remaining: Vec<&str> = classes
        .split_whitespace()
        .filter(|candidate| *candidate != class)
        .collect();
    element.set_class_name(&remaining.join(" "));
}

pub(crate) fn input(id: &str, kind: &str) -> Result<Element, JsValue> {
    let created = element("input", None)?;
    created.set_attribute("type", kind)?;
    created.set_id(id);
    Ok(created)
}

pub(crate) fn input_value(id: &str) -> Result<String, JsValue> {
    document()?
        .get_element_by_id(id)
        .and_then(|found| found.dyn_into::<web_sys::HtmlInputElement>().ok())
        .map(|field| field.value())
        .ok_or_else(|| JsValue::from_str(&format!("missing input #{id}")))
}

fn help_element_id(field_id: &str) -> String {
    format!("{field_id}-help")
}

fn help_toggle_aria_label(label_text: &str) -> String {
    format!("Toggle help for {label_text}")
}

fn toggle_field_help(toggle: &Element, help: &Element) -> Result<(), JsValue> {
    if help.has_attribute("hidden") {
        help.remove_attribute("hidden")?;
        toggle.set_attribute("aria-expanded", "true")?;
    } else {
        help.set_attribute("hidden", "")?;
        toggle.set_attribute("aria-expanded", "false")?;
    }
    Ok(())
}

pub(crate) fn append_field_header(
    wrapper: &Element,
    id: &str,
    label_text: &str,
    for_control: bool,
    help_text: Option<&str>,
) -> Result<(), JsValue> {
    let label = if for_control {
        let el = element_with_class("label", "field-label", Some(label_text))?;
        el.set_attribute("for", id)?;
        el
    } else {
        element_with_class("span", "field-label", Some(label_text))?
    };

    let Some(help) = help_text else {
        return append(wrapper, &label);
    };

    let help_id = help_element_id(id);
    let header = element_with_class("div", "field-header", None)?;
    let toggle = element_with_class("button", "field-help-toggle", None)?;
    toggle.set_attribute("type", "button")?;
    toggle.set_attribute("aria-expanded", "false")?;
    toggle.set_attribute("aria-controls", &help_id)?;
    toggle.set_attribute("aria-label", &help_toggle_aria_label(label_text))?;
    let icon = element_with_class("span", "field-help-icon", None)?;
    icon.set_attribute("aria-hidden", "true")?;
    append(&toggle, &icon)?;
    append(&header, &toggle)?;
    append(&header, &label)?;

    let help_el = element_with_class("p", "field-help", Some(help))?;
    help_el.set_id(&help_id);
    help_el.set_attribute("hidden", "")?;

    let toggle_ref = toggle.clone();
    let help_ref = help_el.clone();
    on_click(&toggle, move || {
        report(toggle_field_help(&toggle_ref, &help_ref));
    })?;

    append(wrapper, &header)?;
    append(wrapper, &help_el)?;
    Ok(())
}

pub(crate) fn form_field(
    id: &str,
    kind: &str,
    label_text: &str,
    required: bool,
    help_text: Option<&str>,
) -> Result<(Element, Element), JsValue> {
    let wrapper = element_with_class("div", "field", None)?;
    append_field_header(&wrapper, id, label_text, true, help_text)?;
    let field_input = input(id, kind)?;
    field_input.set_class_name("input");
    if required {
        field_input.set_attribute("required", "")?;
    }
    append(&wrapper, &field_input)?;
    Ok((wrapper, field_input))
}

fn error_paragraph() -> Result<Element, JsValue> {
    let paragraph = element_with_class("p", "alert alert--error", None)?;
    paragraph.set_id(ERROR_ELEMENT_ID);
    paragraph.set_attribute("role", "alert")?;
    paragraph.set_attribute("aria-live", "assertive")?;
    Ok(paragraph)
}

pub(crate) fn clear_error() {
    if let Some(shown) = document()
        .ok()
        .and_then(|document| document.get_element_by_id(ERROR_ELEMENT_ID))
    {
        shown.set_text_content(None);
    }
}

pub(crate) fn field(value: &Value, key: &str) -> String {
    match &value[key] {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

pub(crate) fn text_cell(text: &str) -> Result<Element, JsValue> {
    element("td", Some(text))
}

/// Replaces the content of `container` with a table of ready-made `td` cells.
pub(crate) fn fill_table(
    container: &Element,
    headers: &[&str],
    rows: &[TableRow],
) -> Result<(), JsValue> {
    if rows.is_empty() {
        container.set_text_content(None);
        append(
            container,
            &element_with_class("p", "empty-state", Some("No entries yet."))?,
        )?;
        return Ok(());
    }

    let table = element_with_class("table", "data-table", None)?;
    let thead = element("thead", None)?;
    let header_row = element("tr", None)?;
    for header in headers {
        let th = element("th", Some(header))?;
        th.set_attribute("scope", "col")?;
        append(&header_row, &th)?;
    }
    append(&thead, &header_row)?;
    append(&table, &thead)?;

    let tbody = element("tbody", None)?;
    for table_row in rows {
        let row = element("tr", None)?;
        if table_row.muted {
            row.set_class_name("is-revoked");
        }
        for (cell, header) in table_row.cells.iter().zip(headers.iter()) {
            cell.set_attribute("data-label", header)?;
            row.append_child(cell)?;
        }
        append(&tbody, &row)?;
    }
    append(&table, &tbody)?;

    container.set_text_content(None);
    append(container, &table)?;
    Ok(())
}

fn json_rows(reply: &Reply, keys: &[&str]) -> Result<Vec<TableRow>, JsValue> {
    reply
        .body
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|item| {
            let cells = keys
                .iter()
                .map(|key| text_cell(&field(item, key)))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(TableRow::new(cells))
        })
        .collect()
}

// ---- Views ----

async fn show_initial_view() -> Result<(), JsValue> {
    let reply = fetch_json("GET", "/api/session", None).await?;
    if reply.status == STATUS_NO_CONTENT {
        render_dashboard()
    } else {
        render_login()
    }
}

fn render_login() -> Result<(), JsValue> {
    let app = app_root()?;
    app.set_text_content(None);

    let shell = element_with_class("main", "auth-shell", None)?;
    let card = element_with_class("section", "panel auth-card", None)?;
    append(
        &card,
        &element_with_class("p", "brand-kicker", Some("SCOMP // CORE"))?,
    )?;
    append(
        &card,
        &element_with_class("h1", "auth-title", Some("Scomp Core"))?,
    )?;
    append(
        &card,
        &element_with_class("p", "auth-subtitle", Some("Admin Console"))?,
    )?;

    let form = element_with_class("form", "stack-form", None)?;
    let (password_field, password_input) =
        form_field("password", "password", "Password", true, None)?;
    password_input.set_attribute("autocomplete", "current-password")?;
    let submit = submit_button("Sign in", "btn btn--primary btn--block")?;
    append(&form, &password_field)?;
    append(&form, &submit)?;
    on(&form, "submit", |event| {
        event.prevent_default();
        spawn_local(async {
            report(sign_in().await);
        });
    })?;

    append(&card, &form)?;
    append(&card, &error_paragraph()?)?;
    append(&shell, &card)?;
    append(&app, &shell)?;
    Ok(())
}

async fn sign_in() -> Result<(), JsValue> {
    clear_error();
    let password = input_value("password")?;
    let reply = fetch_json("POST", "/api/login", Some(json!({ "password": password }))).await?;
    match reply.status {
        STATUS_NO_CONTENT => render_dashboard(),
        STATUS_UNAUTHORIZED => Err(JsValue::from_str(INVALID_PASSWORD)),
        STATUS_SERVICE_UNAVAILABLE => Err(JsValue::from_str(PASSWORD_NOT_CONFIGURED)),
        _ => Err(JsValue::from_str(&reply.error_message())),
    }
}

fn render_dashboard() -> Result<(), JsValue> {
    let app = app_root()?;
    app.set_text_content(None);

    let shell = element_with_class("div", "dashboard-shell", None)?;
    let header = element_with_class("header", "topbar", None)?;
    let brand = element_with_class("div", "brand", None)?;
    let dot = element_with_class("span", "brand-dot", None)?;
    dot.set_attribute("aria-hidden", "true")?;
    append(&brand, &dot)?;
    append(
        &brand,
        &element_with_class("h1", "topbar-title", Some("Scomp Core"))?,
    )?;
    append(&brand, &element_with_class("span", "badge", Some("Admin"))?)?;
    append(&header, &brand)?;

    let sign_out = button("Sign out", "btn btn--ghost")?;
    on_click(&sign_out, || {
        spawn_local(async {
            report(sign_out_now().await);
        });
    })?;
    append(&shell, &header)?;

    let main = element_with_class("main", "dashboard-main", None)?;
    append(&main, &error_paragraph()?)?;

    let runtime_view = runtime_status::mount(&main)?;
    let tokens = tokens_section(&main)?;
    spawn_load_tokens(&tokens);
    router::mount_router_sections(&main, runtime_view.reload_callback())?;
    task_types::mount(&main)?;
    let memory = list_section(&main, "Memory")?;
    spawn_load_list(
        memory,
        "/api/memory",
        &["key", "content", "updated_at"],
        &["Key", "Content", "Updated"],
    );
    let conversations = list_section(&main, "Conversations")?;
    spawn_load_list(
        conversations,
        "/api/conversations",
        &["conversation_id", "harness", "session_id", "updated_at"],
        &["Conversation", "Harness", "ACP session", "Updated"],
    );
    // Attach first: #error becomes document-visible so report() can write
    // to it; everything stays synchronous in one task (no paint between).
    append(&shell, &main)?;
    append(&app, &shell)?;

    // Header children end up as brand, mode switch, Sign out, menu toggle,
    // nav panel — DOM order drives the visual, focus, and AT order.
    mode::mount_mode_control(&header, &main)?;
    append(&header, &sign_out)?;
    nav::mount_nav(&header, &main)?;
    Ok(())
}

async fn sign_out_now() -> Result<(), JsValue> {
    fetch_json("POST", "/api/logout", None).await?;
    render_login()
}

pub(crate) fn section(parent: &Element, title: &str) -> Result<Element, JsValue> {
    let created = element_with_class("section", "panel", None)?;
    let header = element_with_class("div", "panel-header", None)?;
    append(
        &header,
        &element_with_class("h2", "panel-title", Some(title))?,
    )?;
    append(&created, &header)?;
    append(parent, &created)?;
    Ok(created)
}

fn list_section(parent: &Element, title: &str) -> Result<Element, JsValue> {
    let created = section(parent, title)?;
    let table = element_with_class("div", "table-wrap", None)?;
    append(&created, &table)?;
    Ok(table)
}

fn spawn_load_list(
    container: Element,
    path: &'static str,
    keys: &'static [&'static str],
    headers: &'static [&'static str],
) {
    spawn_local(async move {
        report(load_list(&container, path, keys, headers).await);
    });
}

async fn load_list(
    container: &Element,
    path: &str,
    keys: &[&str],
    headers: &[&str],
) -> Result<(), JsValue> {
    let Some(reply) = call("GET", path, None).await? else {
        return Ok(());
    };
    fill_table(container, headers, &json_rows(&reply, keys)?)
}

// ---- API tokens ----

fn tokens_section(parent: &Element) -> Result<TokensView, JsValue> {
    let created = section(parent, "API tokens")?;

    let form = element_with_class("form", "inline-form", None)?;
    let (name_field, name_input) = form_field(
        "token-name",
        "text",
        "Name",
        true,
        Some(
            "Human-readable label identifying which MCP client or integration uses this bearer token (1–64 characters).",
        ),
    )?;
    name_input.set_attribute("placeholder", "e.g. mcp-client")?;
    name_input.set_attribute("maxlength", "64")?;
    let create = submit_button("Create token", "btn btn--primary")?;
    append(&form, &name_field)?;
    append(&form, &create)?;
    append(&created, &form)?;

    let secret = element_with_class("div", "secret-panel", None)?;
    secret.set_attribute("role", "status")?;
    secret.set_attribute("aria-live", "polite")?;
    let table = element_with_class("div", "table-wrap", None)?;
    append(&created, &secret)?;
    append(&created, &table)?;

    let view = TokensView { table, secret };
    let form_view = view.clone();
    on(&form, "submit", move |event| {
        event.prevent_default();
        spawn_token_action(
            &form_view,
            "POST",
            "/api/tokens".to_owned(),
            SecretPanelAction::Show,
        );
    })?;
    Ok(view)
}

fn spawn_load_tokens(view: &TokensView) {
    let view = view.clone();
    spawn_local(async move {
        report(load_tokens(&view).await);
    });
}

fn spawn_token_action(
    view: &TokensView,
    method: &'static str,
    path: String,
    secret_action: SecretPanelAction,
) {
    let view = view.clone();
    spawn_local(async move {
        report(token_action(&view, method, &path, secret_action).await);
    });
}

async fn token_action(
    view: &TokensView,
    method: &str,
    path: &str,
    secret_action: SecretPanelAction,
) -> Result<(), JsValue> {
    clear_error();
    let body = if method == "POST" && path == "/api/tokens" {
        Some(json!({ "name": input_value("token-name")? }))
    } else {
        None
    };
    let Some(reply) = call(method, path, body).await? else {
        return Ok(());
    };
    match secret_action {
        SecretPanelAction::Show => show_secret(view, &field(&reply.body, "secret"))?,
        SecretPanelAction::Clear => view.secret.set_text_content(None),
        SecretPanelAction::Preserve => {}
    }
    load_tokens(view).await
}

fn show_secret(view: &TokensView, secret: &str) -> Result<(), JsValue> {
    view.secret.set_text_content(None);
    append(
        &view.secret,
        &element_with_class("p", "secret-notice", Some(SECRET_NOTICE))?,
    )?;
    let value_row = element_with_class("div", "secret-value", None)?;
    append(
        &value_row,
        &element_with_class("code", "secret", Some(secret))?,
    )?;
    let copy_btn = button(COPY_LABEL, "btn btn--secondary btn--sm")?;
    let copy_target = copy_btn.clone();
    let secret_text = secret.to_owned();
    on_click(&copy_btn, move || {
        let copy_target = copy_target.clone();
        let secret_text = secret_text.clone();
        spawn_local(async move {
            report(copy_secret(&copy_target, &secret_text).await);
        });
    })?;
    append(&value_row, &copy_btn)?;
    append(&view.secret, &value_row)?;
    Ok(())
}

async fn copy_secret(target: &Element, secret: &str) -> Result<(), JsValue> {
    clear_error();
    let window = web_sys::window().ok_or_else(|| JsValue::from_str("no window available"))?;
    if !window.is_secure_context() {
        return Err(JsValue::from_str(CLIPBOARD_UNAVAILABLE));
    }
    let clipboard = window.navigator().clipboard();
    if clipboard.is_undefined() || clipboard.is_null() {
        return Err(JsValue::from_str(CLIPBOARD_UNAVAILABLE));
    }
    JsFuture::from(clipboard.write_text(secret))
        .await
        .map_err(|_| JsValue::from_str(CLIPBOARD_COPY_FAILED))?;
    target.set_text_content(Some(COPIED_LABEL));
    Ok(())
}

async fn load_tokens(view: &TokensView) -> Result<(), JsValue> {
    let Some(reply) = call("GET", "/api/tokens", None).await? else {
        return Ok(());
    };
    let tokens = reply.body.as_array().map(Vec::as_slice).unwrap_or_default();
    let rows = tokens
        .iter()
        .map(|token| token_row(view, token))
        .collect::<Result<Vec<_>, _>>()?;
    fill_table(
        &view.table,
        &["ID", "Name", "Created", "Last used", "Revoked", "Actions"],
        &rows,
    )
}

fn token_row(view: &TokensView, token: &Value) -> Result<TableRow, JsValue> {
    let id = field(token, "id");
    let actions = element_with_class("td", "table-actions", None)?;
    let is_active = token["revoked_at"].is_null();
    if is_active {
        append(
            &actions,
            &token_button(
                view,
                "Rotate",
                "POST",
                format!("/api/tokens/{id}/rotate"),
                SecretPanelAction::Show,
                "btn btn--secondary btn--sm",
            )?,
        )?;
        append(
            &actions,
            &token_button(
                view,
                "Revoke",
                "POST",
                format!("/api/tokens/{id}/revoke"),
                SecretPanelAction::Clear,
                "btn btn--danger btn--sm",
            )?,
        )?;
    } else {
        append(
            &actions,
            &token_button(
                view,
                "Delete",
                "DELETE",
                format!("/api/tokens/{id}"),
                SecretPanelAction::Preserve,
                "btn btn--danger btn--sm",
            )?,
        )?;
    }
    Ok(TableRow {
        cells: vec![
            text_cell(&id)?,
            text_cell(&field(token, "name"))?,
            text_cell(&field(token, "created_at"))?,
            text_cell(&field(token, "last_used_at"))?,
            text_cell(&field(token, "revoked_at"))?,
            actions,
        ],
        muted: !is_active,
    })
}

fn token_button(
    view: &TokensView,
    label: &str,
    method: &'static str,
    path: String,
    secret_action: SecretPanelAction,
    class: &str,
) -> Result<Element, JsValue> {
    let created = button(label, class)?;
    let view = view.clone();
    on_click(&created, move || {
        spawn_token_action(&view, method, path.clone(), secret_action);
    })?;
    Ok(created)
}

pub(crate) fn append(parent: &Element, child: &Element) -> Result<(), JsValue> {
    parent.append_child(child).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_extracts_strings_numbers_and_defaults() {
        let value = json!({
            "str": "s",
            "id": 42,
            "empty": null,
        });
        assert_eq!(field(&value, "str"), "s");
        assert_eq!(field(&value, "id"), "42");
        assert_eq!(field(&value, "empty"), "");
        assert_eq!(field(&value, "missing"), "");
    }

    #[test]
    fn reply_error_message_uses_server_error_or_fallback() {
        let with_error = Reply {
            status: 400,
            body: json!({ "error": "name must be 1 to 64 characters" }),
        };
        assert_eq!(
            with_error.error_message(),
            "Request failed (400): name must be 1 to 64 characters"
        );

        let without_error = Reply {
            status: 500,
            body: Value::Null,
        };
        assert_eq!(
            without_error.error_message(),
            "Request failed (500): unexpected response"
        );
    }

    #[test]
    fn help_id_and_aria_label_match_expected_format() {
        assert_eq!(help_element_id("token-name"), "token-name-help");
        assert_eq!(help_toggle_aria_label("Name"), "Toggle help for Name");
    }
}
