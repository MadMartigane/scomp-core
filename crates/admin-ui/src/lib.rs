//! Admin single page of Scomp Core: plain `web-sys`, no framework.
//!
//! All text goes through `set_text_content`; the page carries no inline script or style.

use serde_json::{Value, json};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{Document, Element, Event, Request, RequestInit, Response};

const STATUS_NO_CONTENT: u16 = 204;
const STATUS_UNAUTHORIZED: u16 = 401;
const STATUS_SERVICE_UNAVAILABLE: u16 = 503;
const ERROR_ELEMENT_ID: &str = "error";
const SECRET_NOTICE: &str = "Copy this token now: it will not be shown again.";
const INVALID_PASSWORD: &str = "Invalid password";
const PASSWORD_NOT_CONFIGURED: &str = "Admin password not configured: run scomp-core hash-password";

/// Status code and parsed JSON body (`Null` when the body is empty).
struct Reply {
    status: u16,
    body: Value,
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

/// Elements of the token section that handlers need to refresh.
#[derive(Clone)]
struct TokensView {
    table: Element,
    secret: Element,
}

#[wasm_bindgen(start)]
pub fn start() -> Result<(), JsValue> {
    spawn_local(async {
        report(show_initial_view().await);
    });
    Ok(())
}

fn report(result: Result<(), JsValue>) {
    let Err(error) = result else { return };
    let message = error
        .as_string()
        .unwrap_or_else(|| format!("unexpected error: {error:?}"));
    web_sys::console::error_1(&JsValue::from_str(&message));
    let shown = document()
        .ok()
        .and_then(|document| document.get_element_by_id(ERROR_ELEMENT_ID));
    if let Some(element) = shown {
        element.set_text_content(Some(&message));
    }
}

fn document() -> Result<Document, JsValue> {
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
async fn call(method: &str, path: &str, body: Option<Value>) -> Result<Option<Reply>, JsValue> {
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

fn element(tag: &str, text: Option<&str>) -> Result<Element, JsValue> {
    let created = document()?.create_element(tag)?;
    created.set_text_content(text);
    Ok(created)
}

fn button(label: &str) -> Result<Element, JsValue> {
    let created = element("button", Some(label))?;
    created.set_attribute("type", "button")?;
    Ok(created)
}

fn on(target: &Element, event: &str, handler: impl FnMut(Event) + 'static) -> Result<(), JsValue> {
    let closure = Closure::<dyn FnMut(Event)>::new(handler);
    target.add_event_listener_with_callback(event, closure.as_ref().unchecked_ref())?;
    closure.forget();
    Ok(())
}

fn on_click(target: &Element, mut action: impl FnMut() + 'static) -> Result<(), JsValue> {
    on(target, "click", move |_| action())
}

fn input(id: &str, kind: &str) -> Result<Element, JsValue> {
    let created = element("input", None)?;
    created.set_attribute("type", kind)?;
    created.set_id(id);
    Ok(created)
}

fn input_value(id: &str) -> Result<String, JsValue> {
    document()?
        .get_element_by_id(id)
        .and_then(|found| found.dyn_into::<web_sys::HtmlInputElement>().ok())
        .map(|field| field.value())
        .ok_or_else(|| JsValue::from_str(&format!("missing input #{id}")))
}

fn error_paragraph() -> Result<Element, JsValue> {
    let paragraph = element("p", None)?;
    paragraph.set_class_name("error");
    paragraph.set_id(ERROR_ELEMENT_ID);
    Ok(paragraph)
}

fn clear_error() {
    if let Some(shown) = document()
        .ok()
        .and_then(|document| document.get_element_by_id(ERROR_ELEMENT_ID))
    {
        shown.set_text_content(None);
    }
}

fn field(value: &Value, key: &str) -> String {
    match &value[key] {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn text_cell(text: &str) -> Result<Element, JsValue> {
    element("td", Some(text))
}

/// Replaces the content of `container` with a table of ready-made `td` cells.
fn fill_table(container: &Element, headers: &[&str], rows: &[Vec<Element>]) -> Result<(), JsValue> {
    let table = element("table", None)?;
    let header_row = element("tr", None)?;
    for header in headers {
        append(&header_row, &element("th", Some(header))?)?;
    }
    append(&table, &header_row)?;
    for cells in rows {
        let row = element("tr", None)?;
        for cell in cells {
            row.append_child(cell)?;
        }
        append(&table, &row)?;
    }
    container.set_text_content(None);
    append(container, &table)?;
    Ok(())
}

fn json_rows(reply: &Reply, keys: &[&str]) -> Result<Vec<Vec<Element>>, JsValue> {
    reply
        .body
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|item| {
            keys.iter()
                .map(|key| text_cell(&field(item, key)))
                .collect()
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
    append(&app, &element("h1", Some("Scomp Core"))?)?;

    let form = element("form", None)?;
    let label = element("label", Some("Password "))?;
    append(&label, &input("password", "password")?)?;
    let submit = element("button", Some("Sign in"))?;
    submit.set_attribute("type", "submit")?;
    append(&form, &label)?;
    append(&form, &submit)?;
    on(&form, "submit", |event| {
        event.prevent_default();
        spawn_local(async {
            report(sign_in().await);
        });
    })?;
    append(&app, &form)?;
    append(&app, &error_paragraph()?)?;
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

    let header = element("header", None)?;
    append(&header, &element("h1", Some("Scomp Core"))?)?;
    let sign_out = button("Sign out")?;
    on_click(&sign_out, || {
        spawn_local(async {
            report(sign_out_now().await);
        });
    })?;
    append(&header, &sign_out)?;
    append(&app, &header)?;
    append(&app, &error_paragraph()?)?;

    let tokens = tokens_section(&app)?;
    spawn_load_tokens(&tokens);
    let memory = list_section(&app, "Memory")?;
    spawn_load_list(
        memory,
        "/api/memory",
        &["key", "content", "updated_at"],
        &["Key", "Content", "Updated"],
    );
    let conversations = list_section(&app, "Conversations")?;
    spawn_load_list(
        conversations,
        "/api/conversations",
        &["conversation_id", "harness", "session_id", "updated_at"],
        &["Conversation", "Harness", "ACP session", "Updated"],
    );
    Ok(())
}

async fn sign_out_now() -> Result<(), JsValue> {
    fetch_json("POST", "/api/logout", None).await?;
    render_login()
}

fn section(app: &Element, title: &str) -> Result<Element, JsValue> {
    let created = element("section", None)?;
    append(&created, &element("h2", Some(title))?)?;
    append(app, &created)?;
    Ok(created)
}

fn list_section(app: &Element, title: &str) -> Result<Element, JsValue> {
    let created = section(app, title)?;
    let table = element("div", None)?;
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

fn tokens_section(app: &Element) -> Result<TokensView, JsValue> {
    let created = section(app, "API tokens")?;

    let form = element("form", None)?;
    let label = element("label", Some("Name "))?;
    append(&label, &input("token-name", "text")?)?;
    let create = element("button", Some("Create token"))?;
    create.set_attribute("type", "submit")?;
    append(&form, &label)?;
    append(&form, &create)?;
    append(&created, &form)?;

    let secret = element("div", None)?;
    let table = element("div", None)?;
    append(&created, &secret)?;
    append(&created, &table)?;

    let view = TokensView { table, secret };
    let form_view = view.clone();
    on(&form, "submit", move |event| {
        event.prevent_default();
        spawn_token_action(&form_view, "POST", "/api/tokens".to_owned(), true);
    })?;
    Ok(view)
}

fn spawn_load_tokens(view: &TokensView) {
    let view = view.clone();
    spawn_local(async move {
        report(load_tokens(&view).await);
    });
}

fn spawn_token_action(view: &TokensView, method: &'static str, path: String, shows_secret: bool) {
    let view = view.clone();
    spawn_local(async move {
        report(token_action(&view, method, &path, shows_secret).await);
    });
}

async fn token_action(
    view: &TokensView,
    method: &str,
    path: &str,
    shows_secret: bool,
) -> Result<(), JsValue> {
    clear_error();
    let body = if path == "/api/tokens" {
        Some(json!({ "name": input_value("token-name")? }))
    } else {
        None
    };
    let Some(reply) = call(method, path, body).await? else {
        return Ok(());
    };
    if shows_secret {
        show_secret(view, &field(&reply.body, "secret"))?;
    } else {
        view.secret.set_text_content(None);
    }
    load_tokens(view).await
}

fn show_secret(view: &TokensView, secret: &str) -> Result<(), JsValue> {
    let code = element("code", Some(secret))?;
    code.set_class_name("secret");
    view.secret.set_text_content(Some(SECRET_NOTICE));
    append(&view.secret, &code)?;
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

fn token_row(view: &TokensView, token: &Value) -> Result<Vec<Element>, JsValue> {
    let id = field(token, "id");
    let actions = element("td", None)?;
    if token["revoked_at"].is_null() {
        append(
            &actions,
            &token_button(view, "Rotate", "rotate", &id, true)?,
        )?;
        append(
            &actions,
            &token_button(view, "Revoke", "revoke", &id, false)?,
        )?;
    }
    Ok(vec![
        text_cell(&id)?,
        text_cell(&field(token, "name"))?,
        text_cell(&field(token, "created_at"))?,
        text_cell(&field(token, "last_used_at"))?,
        text_cell(&field(token, "revoked_at"))?,
        actions,
    ])
}

fn token_button(
    view: &TokensView,
    label: &str,
    action: &str,
    id: &str,
    shows_secret: bool,
) -> Result<Element, JsValue> {
    let created = button(label)?;
    let view = view.clone();
    let path = format!("/api/tokens/{id}/{action}");
    on_click(&created, move || {
        spawn_token_action(&view, "POST", path.clone(), shows_secret);
    })?;
    Ok(created)
}

fn append(parent: &Element, child: &Element) -> Result<(), JsValue> {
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
}
