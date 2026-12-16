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

#[tokio::test]
async fn router_routes_require_session_and_set_no_store() -> Result<(), Box<dyn std::error::Error>>
{
    let app = app(&Store::open_in_memory()?)?;

    for (method, uri) in [
        ("GET", "/api/router/harnesses"),
        ("GET", "/api/router/config"),
        ("GET", "/api/router/rules"),
    ] {
        let reply = call(&app, method, uri, None, None).await?;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
        assert_eq!(reply.cache_control.as_deref(), Some("no-store"));
        assert_eq!(reply.body["error"], "not authenticated");
    }

    Ok(())
}

#[tokio::test]
async fn harness_crud_and_validation_lifecycle() -> Result<(), Box<dyn std::error::Error>> {
    let app = app(&Store::open_in_memory()?)?;
    let cookie = login(&app).await?;
    let cookie = Some(cookie.as_str());

    let empty = call(&app, "GET", "/api/router/harnesses", cookie, None).await?;
    assert_eq!(empty.status, StatusCode::OK);
    assert_eq!(empty.cache_control.as_deref(), Some("no-store"));
    assert_eq!(empty.body, json!([]));

    let invalid_name = call(
        &app,
        "POST",
        "/api/router/harnesses",
        cookie,
        Some(json!({ "name": "bad name!", "command": "claude" })),
    )
    .await?;
    assert_eq!(invalid_name.status, StatusCode::BAD_REQUEST);

    let invalid_timeout = call(
        &app,
        "POST",
        "/api/router/harnesses",
        cookie,
        Some(json!({ "name": "claude", "command": "claude", "turn_timeout_secs": 0 })),
    )
    .await?;
    assert_eq!(invalid_timeout.status, StatusCode::BAD_REQUEST);

    let unknown_field = call(
        &app,
        "POST",
        "/api/router/harnesses",
        cookie,
        Some(json!({ "name": "claude", "command": "claude", "extra": true })),
    )
    .await?;
    assert_eq!(unknown_field.status, StatusCode::UNPROCESSABLE_ENTITY);

    let created = call(
        &app,
        "POST",
        "/api/router/harnesses",
        cookie,
        Some(json!({
            "name": "claude-code",
            "command": "claude",
            "args": ["--acp"],
            "env": { "ANTHROPIC_MODEL": "sonnet" },
            "turn_timeout_secs": 120,
            "permission_default": "reject",
            "capabilities": {
                "domains": ["code", "review"],
                "priority": 10,
                "max_concurrent_sessions": 4
            }
        })),
    )
    .await?;
    assert_eq!(created.status, StatusCode::CREATED);
    assert_eq!(created.cache_control.as_deref(), Some("no-store"));
    assert_eq!(created.body["name"], "claude-code");
    assert_eq!(created.body["enabled"], true);
    assert_eq!(created.body["health_check"]["interval_secs"], 30);

    let duplicate = call(
        &app,
        "POST",
        "/api/router/harnesses",
        cookie,
        Some(json!({ "name": "claude-code", "command": "claude" })),
    )
    .await?;
    assert_eq!(duplicate.status, StatusCode::CONFLICT);

    let fetched = call(
        &app,
        "GET",
        "/api/router/harnesses/claude-code",
        cookie,
        None,
    )
    .await?;
    assert_eq!(fetched.status, StatusCode::OK);
    assert_eq!(fetched.cache_control.as_deref(), Some("no-store"));
    assert_eq!(fetched.body["command"], "claude");

    let updated = call(
        &app,
        "PUT",
        "/api/router/harnesses/claude-code",
        cookie,
        Some(json!({
            "command": "claude-cli",
            "args": ["--acp", "--verbose"],
            "enabled": true,
            "permission_default": "allow"
        })),
    )
    .await?;
    assert_eq!(updated.status, StatusCode::OK);
    assert_eq!(updated.body["command"], "claude-cli");
    assert_eq!(updated.body["permission_default"], "allow");

    let disabled = call(
        &app,
        "POST",
        "/api/router/harnesses/claude-code/disable",
        cookie,
        None,
    )
    .await?;
    assert_eq!(disabled.status, StatusCode::OK);
    assert_eq!(disabled.cache_control.as_deref(), Some("no-store"));
    assert_eq!(disabled.body["enabled"], false);

    let enabled = call(
        &app,
        "POST",
        "/api/router/harnesses/claude-code/enable",
        cookie,
        None,
    )
    .await?;
    assert_eq!(enabled.status, StatusCode::OK);
    assert_eq!(enabled.body["enabled"], true);

    let deleted = call(
        &app,
        "DELETE",
        "/api/router/harnesses/claude-code",
        cookie,
        None,
    )
    .await?;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    assert_eq!(deleted.cache_control.as_deref(), Some("no-store"));

    let missing = call(
        &app,
        "GET",
        "/api/router/harnesses/claude-code",
        cookie,
        None,
    )
    .await?;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);

    Ok(())
}

#[tokio::test]
async fn router_config_and_rules_validation_and_referential_protection()
-> Result<(), Box<dyn std::error::Error>> {
    let app = app(&Store::open_in_memory()?)?;
    let cookie = login(&app).await?;
    let cookie = Some(cookie.as_str());

    let defaults = call(&app, "GET", "/api/router/config", cookie, None).await?;
    assert_eq!(defaults.status, StatusCode::OK);
    assert_eq!(defaults.cache_control.as_deref(), Some("no-store"));
    assert_eq!(defaults.body["strategy"], "capability_first");
    assert_eq!(defaults.body["classifier"]["kind"], "rules");
    assert_eq!(defaults.body["audit"]["sinks"], json!(["tracing_json"]));

    // Create two harnesses: one enabled, one disabled.
    for (name, enabled) in [("primary", true), ("backup", true), ("offline", false)] {
        let res = call(
            &app,
            "POST",
            "/api/router/harnesses",
            cookie,
            Some(json!({ "name": name, "command": name, "enabled": enabled })),
        )
        .await?;
        assert_eq!(res.status, StatusCode::CREATED);
    }

    // default_harness referencing missing or disabled harness -> 400
    let missing_default = call(
        &app,
        "PUT",
        "/api/router/config",
        cookie,
        Some(json!({ "strategy": "default_only", "default_harness": "nope" })),
    )
    .await?;
    assert_eq!(missing_default.status, StatusCode::BAD_REQUEST);

    let disabled_default = call(
        &app,
        "PUT",
        "/api/router/config",
        cookie,
        Some(json!({ "strategy": "default_only", "default_harness": "offline" })),
    )
    .await?;
    assert_eq!(disabled_default.status, StatusCode::BAD_REQUEST);

    // external_http without endpoint -> 400
    let missing_endpoint = call(
        &app,
        "PUT",
        "/api/router/config",
        cookie,
        Some(json!({
            "strategy": "capability_first",
            "classifier": { "kind": "external_http", "timeout_ms": 250 }
        })),
    )
    .await?;
    assert_eq!(missing_endpoint.status, StatusCode::BAD_REQUEST);

    // Valid router config update pointing default_harness to primary
    let config_updated = call(
        &app,
        "PUT",
        "/api/router/config",
        cookie,
        Some(json!({
            "strategy": "rules_only",
            "default_harness": "primary",
            "allow_conversation_reroute": true,
            "classifier": {
                "kind": "composite",
                "timeout_ms": 300,
                "endpoint": "https://classifier.internal/classify"
            },
            "audit": {
                "channel_capacity": 2048,
                "drop_policy": "block_with_timeout",
                "block_timeout_ms": 100,
                "sinks": ["tracing_json", "sqlite_batch"],
                "batch_size": 32,
                "flush_interval_ms": 250
            }
        })),
    )
    .await?;
    assert_eq!(config_updated.status, StatusCode::OK);
    assert_eq!(config_updated.cache_control.as_deref(), Some("no-store"));
    assert_eq!(config_updated.body["default_harness"], "primary");

    // Rule validation failures -> 400
    for bad_rule in [
        json!({ "id": "r1", "target_harness": "missing" }),
        json!({ "id": "r1", "target_harness": "offline" }),
        json!({ "id": "r1", "target_harness": "primary", "fallback_harnesses": ["primary"] }),
        json!({ "id": "r1", "target_harness": "primary", "fallback_harnesses": ["offline"] }),
        json!({ "id": "r1", "target_harness": "primary", "timeout_secs": 0 }),
    ] {
        let res = call(&app, "POST", "/api/router/rules", cookie, Some(bad_rule)).await?;
        assert_eq!(res.status, StatusCode::BAD_REQUEST);
    }

    // Create rule targeting primary with fallback backup
    let created_rule = call(
        &app,
        "POST",
        "/api/router/rules",
        cookie,
        Some(json!({
            "id": "code-rule",
            "position": 1,
            "match_domains": ["code"],
            "match_keywords": ["refactor"],
            "match_mime_types": ["text/rust"],
            "target_harness": "primary",
            "fallback_harnesses": ["backup"],
            "timeout_secs": 90,
            "permission_override": "allow"
        })),
    )
    .await?;
    assert_eq!(created_rule.status, StatusCode::CREATED);
    assert_eq!(created_rule.cache_control.as_deref(), Some("no-store"));

    let dup_rule = call(
        &app,
        "POST",
        "/api/router/rules",
        cookie,
        Some(json!({ "id": "code-rule", "target_harness": "primary" })),
    )
    .await?;
    assert_eq!(dup_rule.status, StatusCode::CONFLICT);

    let got_rule = call(&app, "GET", "/api/router/rules/code-rule", cookie, None).await?;
    assert_eq!(got_rule.status, StatusCode::OK);
    assert_eq!(got_rule.body["position"], 1);

    // Referential protection: primary (default_harness + target_harness) and backup (fallback)
    for uri in [
        "/api/router/harnesses/primary/disable",
        "/api/router/harnesses/backup/disable",
    ] {
        let res = call(&app, "POST", uri, cookie, None).await?;
        assert_eq!(res.status, StatusCode::CONFLICT);
    }
    let put_disable = call(
        &app,
        "PUT",
        "/api/router/harnesses/primary",
        cookie,
        Some(json!({ "command": "primary", "enabled": false })),
    )
    .await?;
    assert_eq!(put_disable.status, StatusCode::CONFLICT);

    for uri in [
        "/api/router/harnesses/primary",
        "/api/router/harnesses/backup",
    ] {
        let res = call(&app, "DELETE", uri, cookie, None).await?;
        assert_eq!(res.status, StatusCode::CONFLICT);
    }

    // Update rule to remove backup fallback; now backup can be disabled and deleted.
    let updated_rule = call(
        &app,
        "PUT",
        "/api/router/rules/code-rule",
        cookie,
        Some(json!({
            "position": 2,
            "target_harness": "primary",
            "fallback_harnesses": []
        })),
    )
    .await?;
    assert_eq!(updated_rule.status, StatusCode::OK);
    assert_eq!(updated_rule.body["position"], 2);

    let del_backup = call(&app, "DELETE", "/api/router/harnesses/backup", cookie, None).await?;
    assert_eq!(del_backup.status, StatusCode::NO_CONTENT);

    // Delete rule, clear default_harness, then primary can be deleted.
    let del_rule = call(&app, "DELETE", "/api/router/rules/code-rule", cookie, None).await?;
    assert_eq!(del_rule.status, StatusCode::NO_CONTENT);

    // Still referenced by default_harness -> 409
    let del_primary_blocked = call(
        &app,
        "DELETE",
        "/api/router/harnesses/primary",
        cookie,
        None,
    )
    .await?;
    assert_eq!(del_primary_blocked.status, StatusCode::CONFLICT);

    let clear_default = call(
        &app,
        "PUT",
        "/api/router/config",
        cookie,
        Some(json!({ "strategy": "capability_first", "default_harness": null })),
    )
    .await?;
    assert_eq!(clear_default.status, StatusCode::OK);

    let del_primary = call(
        &app,
        "DELETE",
        "/api/router/harnesses/primary",
        cookie,
        None,
    )
    .await?;
    assert_eq!(del_primary.status, StatusCode::NO_CONTENT);

    Ok(())
}

#[tokio::test]
async fn router_rejects_u64_values_exceeding_i64_max() -> Result<(), Box<dyn std::error::Error>> {
    let app = app(&Store::open_in_memory()?)?;
    let cookie = login(&app).await?;
    let cookie = Some(cookie.as_str());

    // Required u64 field exceeding i64::MAX -> 400 Bad Request
    let bad_interval = call(
        &app,
        "POST",
        "/api/router/harnesses",
        cookie,
        Some(json!({
            "name": "overflow-test",
            "command": "echo",
            "health_check": {
                "interval_secs": u64::MAX,
                "failure_threshold": 1,
                "cooldown_secs": 10
            }
        })),
    )
    .await?;
    assert_eq!(bad_interval.status, StatusCode::BAD_REQUEST);

    // Optional u64 field exceeding i64::MAX -> 400 Bad Request
    let bad_timeout = call(
        &app,
        "POST",
        "/api/router/harnesses",
        cookie,
        Some(json!({
            "name": "overflow-test",
            "command": "echo",
            "turn_timeout_secs": u64::MAX
        })),
    )
    .await?;
    assert_eq!(bad_timeout.status, StatusCode::BAD_REQUEST);

    Ok(())
}
