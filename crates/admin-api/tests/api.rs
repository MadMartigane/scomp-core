use axum::Router;
use axum::body::Body;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, SET_COOKIE};
use axum::http::{Request, StatusCode};
use scomp_admin_api::{AdminError, AdminState, hash_password, router};
use scomp_storage::{GLOBAL_SECTOR, Store};
use serde_json::{Value, json};
use tower::ServiceExt;

const PASSWORD: &str = "correct horse";

struct Reply {
    status: StatusCode,
    set_cookie: Option<String>,
    cache_control: Option<String>,
    body: Value,
}

fn app(store: &Store) -> Result<Router, Box<dyn std::error::Error>> {
    let state = AdminState::new(store.clone(), Some(hash_password(PASSWORD)?))?;
    Ok(router(state))
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> Result<Reply, Box<dyn std::error::Error>> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(cookie) = cookie {
        builder = builder.header(COOKIE, cookie);
    }
    let request = match body {
        Some(json) => builder
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(json.to_string()))?,
        None => builder.body(Body::empty())?,
    };
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let set_cookie = response
        .headers()
        .get(SET_COOKIE)
        .map(|value| value.to_str().map(str::to_owned))
        .transpose()?;
    let cache_control = response
        .headers()
        .get(CACHE_CONTROL)
        .map(|value| value.to_str().map(str::to_owned))
        .transpose()?;
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Ok(Reply {
        status,
        set_cookie,
        cache_control,
        body,
    })
}

async fn login(app: &Router) -> Result<String, Box<dyn std::error::Error>> {
    let reply = call(
        app,
        "POST",
        "/api/login",
        None,
        Some(json!({ "password": PASSWORD })),
    )
    .await?;
    let cookie = reply.set_cookie.ok_or("missing Set-Cookie")?;
    Ok(cookie.split(';').next().unwrap_or_default().to_owned())
}

#[tokio::test]
async fn login_sets_session_cookie() -> Result<(), Box<dyn std::error::Error>> {
    let app = app(&Store::open_in_memory()?)?;
    let wrong = call(
        &app,
        "POST",
        "/api/login",
        None,
        Some(json!({ "password": "nope" })),
    )
    .await?;
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);
    assert_eq!(wrong.body["error"], "invalid password");

    let right = call(
        &app,
        "POST",
        "/api/login",
        None,
        Some(json!({ "password": PASSWORD })),
    )
    .await?;
    assert_eq!(right.status, StatusCode::NO_CONTENT);
    let cookie = right.set_cookie.ok_or("missing Set-Cookie")?;
    assert!(cookie.starts_with("scomp_admin="));
    assert!(cookie.contains("HttpOnly"));
    assert!(cookie.contains("SameSite=Strict"));
    Ok(())
}

#[tokio::test]
async fn api_requires_session() -> Result<(), Box<dyn std::error::Error>> {
    let app = app(&Store::open_in_memory()?)?;
    let anonymous = call(&app, "GET", "/api/tokens", None, None).await?;
    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);
    assert_eq!(anonymous.body["error"], "not authenticated");

    let cookie = login(&app).await?;
    let session = call(&app, "GET", "/api/session", Some(&cookie), None).await?;
    assert_eq!(session.status, StatusCode::NO_CONTENT);

    let logout = call(&app, "POST", "/api/logout", Some(&cookie), None).await?;
    assert_eq!(logout.status, StatusCode::NO_CONTENT);
    let after = call(&app, "GET", "/api/session", Some(&cookie), None).await?;
    assert_eq!(after.status, StatusCode::UNAUTHORIZED);
    Ok(())
}

#[tokio::test]
async fn token_lifecycle() -> Result<(), Box<dyn std::error::Error>> {
    let app = app(&Store::open_in_memory()?)?;
    let cookie = login(&app).await?;
    let cookie = Some(cookie.as_str());

    let created = call(
        &app,
        "POST",
        "/api/tokens",
        cookie,
        Some(json!({ "name": "ci" })),
    )
    .await?;
    assert_eq!(created.status, StatusCode::CREATED);
    let secret = created.body["secret"].as_str().ok_or("missing secret")?;
    assert_eq!(secret.len(), 70);
    assert!(secret.starts_with("scomp_"));
    let id = created.body["token"]["id"].as_i64().ok_or("missing id")?;

    let listed = call(&app, "GET", "/api/tokens", cookie, None).await?;
    assert_eq!(listed.body.as_array().map(Vec::len), Some(1));

    let rotated = call(
        &app,
        "POST",
        &format!("/api/tokens/{id}/rotate"),
        cookie,
        None,
    )
    .await?;
    assert_eq!(rotated.status, StatusCode::OK);
    assert_ne!(rotated.body["secret"].as_str(), Some(secret));

    let revoked = call(
        &app,
        "POST",
        &format!("/api/tokens/{id}/revoke"),
        cookie,
        None,
    )
    .await?;
    assert_eq!(revoked.status, StatusCode::NO_CONTENT);

    let again = call(
        &app,
        "POST",
        &format!("/api/tokens/{id}/rotate"),
        cookie,
        None,
    )
    .await?;
    assert_eq!(again.status, StatusCode::NOT_FOUND);
    assert_eq!(again.body["error"], "token not found or revoked");

    let blank = call(
        &app,
        "POST",
        "/api/tokens",
        cookie,
        Some(json!({ "name": "  " })),
    )
    .await?;
    assert_eq!(blank.status, StatusCode::BAD_REQUEST);
    assert_eq!(blank.body["error"], "name must be 1 to 64 characters");
    Ok(())
}

#[tokio::test]
async fn memory_and_conversations_are_listed() -> Result<(), Box<dyn std::error::Error>> {
    let store = Store::open_in_memory()?;
    store.memory_set(GLOBAL_SECTOR, "k", "v")?;
    store.conversation_insert("c1", "omp", "s1")?;
    let app = app(&store)?;
    let cookie = login(&app).await?;

    let memory = call(&app, "GET", "/api/memory", Some(&cookie), None).await?;
    assert_eq!(memory.body.as_array().map(Vec::len), Some(1));
    assert_eq!(memory.body[0]["key"], "k");
    assert_eq!(memory.body[0]["content"], "v");

    let conversations = call(&app, "GET", "/api/conversations", Some(&cookie), None).await?;
    assert_eq!(conversations.body.as_array().map(Vec::len), Some(1));
    assert_eq!(conversations.body[0]["conversation_id"], "c1");
    assert_eq!(conversations.body[0]["session_id"], "s1");
    Ok(())
}

#[tokio::test]
async fn login_without_configured_password() -> Result<(), Box<dyn std::error::Error>> {
    let app = router(AdminState::new(Store::open_in_memory()?, None)?);
    let reply = call(
        &app,
        "POST",
        "/api/login",
        None,
        Some(json!({ "password": PASSWORD })),
    )
    .await?;
    assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(reply.body["error"], "admin password not configured");
    Ok(())
}

#[test]
fn invalid_hash_is_rejected() -> Result<(), Box<dyn std::error::Error>> {
    let result = AdminState::new(Store::open_in_memory()?, Some("not-a-phc".into()));
    assert!(matches!(result, Err(AdminError::InvalidHash(_))));
    Ok(())
}

#[tokio::test]
async fn api_sets_no_store_and_unknown_api_returns_404() -> Result<(), Box<dyn std::error::Error>> {
    let app = app(&Store::open_in_memory()?)?;

    let login_reply = call(
        &app,
        "POST",
        "/api/login",
        None,
        Some(json!({ "password": PASSWORD })),
    )
    .await?;
    assert_eq!(login_reply.status, StatusCode::NO_CONTENT);
    assert_eq!(login_reply.cache_control.as_deref(), Some("no-store"));

    let cookie = login(&app).await?;
    let tokens_reply = call(&app, "GET", "/api/tokens", Some(&cookie), None).await?;
    assert_eq!(tokens_reply.status, StatusCode::OK);
    assert_eq!(tokens_reply.cache_control.as_deref(), Some("no-store"));

    let unknown_reply = call(&app, "GET", "/api/unknown", Some(&cookie), None).await?;
    assert_eq!(unknown_reply.status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn delete_token_requires_session_and_revocation() -> Result<(), Box<dyn std::error::Error>> {
    let app = app(&Store::open_in_memory()?)?;

    let anonymous = call(&app, "DELETE", "/api/tokens/1", None, None).await?;
    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);
    assert_eq!(anonymous.body["error"], "not authenticated");

    let cookie = login(&app).await?;
    let cookie = Some(cookie.as_str());

    let created = call(
        &app,
        "POST",
        "/api/tokens",
        cookie,
        Some(json!({ "name": "temp" })),
    )
    .await?;
    assert_eq!(created.status, StatusCode::CREATED);
    let id = created.body["token"]["id"].as_i64().ok_or("missing id")?;

    let active_delete = call(&app, "DELETE", &format!("/api/tokens/{id}"), cookie, None).await?;
    assert_eq!(active_delete.status, StatusCode::NOT_FOUND);
    assert_eq!(
        active_delete.body["error"],
        "token not found or not revoked"
    );

    let listed = call(&app, "GET", "/api/tokens", cookie, None).await?;
    assert_eq!(listed.body.as_array().map(Vec::len), Some(1));

    let missing_delete = call(&app, "DELETE", "/api/tokens/999999", cookie, None).await?;
    assert_eq!(missing_delete.status, StatusCode::NOT_FOUND);
    assert_eq!(
        missing_delete.body["error"],
        "token not found or not revoked"
    );

    let revoked = call(
        &app,
        "POST",
        &format!("/api/tokens/{id}/revoke"),
        cookie,
        None,
    )
    .await?;
    assert_eq!(revoked.status, StatusCode::NO_CONTENT);

    let deleted = call(&app, "DELETE", &format!("/api/tokens/{id}"), cookie, None).await?;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    assert_eq!(deleted.cache_control.as_deref(), Some("no-store"));

    let listed_after = call(&app, "GET", "/api/tokens", cookie, None).await?;
    assert_eq!(listed_after.body.as_array().map(Vec::len), Some(0));

    let second_delete = call(&app, "DELETE", &format!("/api/tokens/{id}"), cookie, None).await?;
    assert_eq!(second_delete.status, StatusCode::NOT_FOUND);
    assert_eq!(
        second_delete.body["error"],
        "token not found or not revoked"
    );

    Ok(())
}
