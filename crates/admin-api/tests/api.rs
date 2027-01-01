use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::Router;
use axum::body::Body;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, SET_COOKIE};
use axum::http::{Request, StatusCode};
use scomp_admin_api::{
    AdminError, AdminState, DEFAULT_HARNESS_WORKDIR, SUPPORTED_HARNESS_COMMANDS, hash_password,
    router,
};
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
    app_with_workdir(store, std::env::temp_dir())
}

fn app_with_workdir(
    store: &Store,
    base_workdir: PathBuf,
) -> Result<Router, Box<dyn std::error::Error>> {
    let state = AdminState::new(store.clone(), Some(hash_password(PASSWORD)?), base_workdir)?;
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
    let app = router(AdminState::new(
        Store::open_in_memory()?,
        None,
        std::env::temp_dir(),
    )?);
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
    let result = AdminState::new(
        Store::open_in_memory()?,
        Some("not-a-phc".into()),
        std::env::temp_dir(),
    );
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
        ("GET", "/api/router/harness-options"),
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

fn full_harness_put(command: &str, enabled: bool, env: Value) -> Value {
    json!({
        "command": command,
        "model": null,
        "args": [],
        "env": env,
        "enabled": enabled,
        "workdir": null,
        "turn_timeout_secs": null,
        "turn_idle_timeout_secs": null,
        "permission_default": null,
        "capabilities": {
            "domains": [],
            "tags": [],
            "languages": [],
            "priority": 0,
            "max_concurrent_sessions": null
        },
        "health_check": {
            "interval_secs": 30,
            "failure_threshold": 3,
            "cooldown_secs": 60
        }
    })
}

fn full_config_put(strategy: &str, default_harness: Option<&str>) -> Value {
    json!({
        "strategy": strategy,
        "default_harness": default_harness,
        "allow_conversation_reroute": false,
        "classifier": {
            "kind": "rules",
            "timeout_ms": 500,
            "endpoint": null
        },
        "audit": {
            "channel_capacity": 1024,
            "drop_policy": "drop_newest",
            "block_timeout_ms": 50,
            "sinks": ["tracing_json"],
            "batch_size": 64,
            "flush_interval_ms": 500
        }
    })
}

fn full_rule_put(position: i64, target_harness: &str, fallback_harnesses: Value) -> Value {
    json!({
        "position": position,
        "match_domains": [],
        "match_keywords": [],
        "match_mime_types": [],
        "target_harness": target_harness,
        "fallback_harnesses": fallback_harnesses,
        "timeout_secs": null,
        "permission_override": null
    })
}

#[tokio::test]
async fn harness_crud_and_validation_lifecycle() -> Result<(), Box<dyn std::error::Error>> {
    let app = app(&Store::open_in_memory()?)?;
    let cookie = login(&app).await?;
    let cookie = Some(cookie.as_str());

    let initial = call(&app, "GET", "/api/router/harnesses", cookie, None).await?;
    assert_eq!(initial.status, StatusCode::OK);
    assert_eq!(initial.cache_control.as_deref(), Some("no-store"));
    let initial_names: Vec<&str> = initial
        .body
        .as_array()
        .ok_or("expected array")?
        .iter()
        .filter_map(|item| item["name"].as_str())
        .collect();
    assert_eq!(initial_names, vec!["agy", "omp", "vibe"]);

    let invalid_name = call(
        &app,
        "POST",
        "/api/router/harnesses",
        cookie,
        Some(json!({ "name": "bad name!", "command": "agy" })),
    )
    .await?;
    assert_eq!(invalid_name.status, StatusCode::BAD_REQUEST);

    let invalid_timeout = call(
        &app,
        "POST",
        "/api/router/harnesses",
        cookie,
        Some(json!({ "name": "claude", "command": "agy", "turn_timeout_secs": 0 })),
    )
    .await?;
    assert_eq!(invalid_timeout.status, StatusCode::BAD_REQUEST);

    let unknown_field = call(
        &app,
        "POST",
        "/api/router/harnesses",
        cookie,
        Some(json!({ "name": "claude", "command": "agy", "extra": true })),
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
            "command": "agy",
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
    assert_eq!(
        created.body["env"],
        json!({ "ANTHROPIC_MODEL": { "set": true } })
    );
    assert_eq!(created.body["health_check"]["interval_secs"], 30);

    let duplicate = call(
        &app,
        "POST",
        "/api/router/harnesses",
        cookie,
        Some(json!({ "name": "claude-code", "command": "agy" })),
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
    assert_eq!(fetched.body["command"], "agy");
    assert_eq!(
        fetched.body["env"],
        json!({ "ANTHROPIC_MODEL": { "set": true } })
    );

    let updated = call(
        &app,
        "PUT",
        "/api/router/harnesses/claude-code",
        cookie,
        Some(json!({
            "command": "omp",
            "args": ["--acp", "--verbose"],
            "env": { "ANTHROPIC_MODEL": { "set": true } },
            "enabled": true,
            "workdir": null,
            "turn_timeout_secs": 120,
            "permission_default": "allow",
            "capabilities": {
                "domains": ["code", "review"],
                "priority": 10,
                "max_concurrent_sessions": 4
            },
            "health_check": {
                "interval_secs": 30,
                "failure_threshold": 3,
                "cooldown_secs": 60
            }
        })),
    )
    .await?;
    assert_eq!(updated.status, StatusCode::OK);
    assert_eq!(updated.body["command"], "omp");
    assert_eq!(updated.body["permission_default"], "allow");
    assert_eq!(
        updated.body["env"],
        json!({ "ANTHROPIC_MODEL": { "set": true } })
    );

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
    assert_eq!(
        disabled.body["env"],
        json!({ "ANTHROPIC_MODEL": { "set": true } })
    );

    // Partial PUT omitting `enabled` or `args` is rejected and never re-enables a disabled harness.
    for partial_body in [
        json!({ "command": "omp" }),
        json!({
            "command": "omp",
            "args": [],
            "env": {},
            "workdir": null,
            "turn_timeout_secs": null,
            "permission_default": null,
            "capabilities": { "domains": [], "tags": [], "languages": [], "priority": 0, "max_concurrent_sessions": null },
            "health_check": { "interval_secs": 30, "failure_threshold": 3, "cooldown_secs": 60 }
        }),
        json!({
            "command": "omp",
            "env": {},
            "enabled": true,
            "workdir": null,
            "turn_timeout_secs": null,
            "permission_default": null,
            "capabilities": { "domains": [], "tags": [], "languages": [], "priority": 0, "max_concurrent_sessions": null },
            "health_check": { "interval_secs": 30, "failure_threshold": 3, "cooldown_secs": 60 }
        }),
    ] {
        let partial = call(
            &app,
            "PUT",
            "/api/router/harnesses/claude-code",
            cookie,
            Some(partial_body),
        )
        .await?;
        assert_eq!(partial.status, StatusCode::UNPROCESSABLE_ENTITY);
    }
    let still_disabled = call(
        &app,
        "GET",
        "/api/router/harnesses/claude-code",
        cookie,
        None,
    )
    .await?;
    assert_eq!(still_disabled.body["enabled"], false);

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
    assert_eq!(
        enabled.body["env"],
        json!({ "ANTHROPIC_MODEL": { "set": true } })
    );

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

    // 404 on PUT / enable / disable / DELETE for unknown or deleted harness
    let missing_put = call(
        &app,
        "PUT",
        "/api/router/harnesses/claude-code",
        cookie,
        Some(full_harness_put("agy", true, json!({}))),
    )
    .await?;
    assert_eq!(missing_put.status, StatusCode::NOT_FOUND);

    for (method, uri) in [
        ("POST", "/api/router/harnesses/claude-code/enable"),
        ("POST", "/api/router/harnesses/claude-code/disable"),
        ("DELETE", "/api/router/harnesses/claude-code"),
    ] {
        let res = call(&app, method, uri, cookie, None).await?;
        assert_eq!(res.status, StatusCode::NOT_FOUND);
    }

    Ok(())
}

#[tokio::test]
async fn harness_idle_timeout_round_trip_and_cross_validation()
-> Result<(), Box<dyn std::error::Error>> {
    let app = app(&Store::open_in_memory()?)?;
    let cookie = login(&app).await?;
    let cookie = Some(cookie.as_str());

    // Create with both overrides (idle <= cap) is accepted and round-trips.
    let created = call(
        &app,
        "POST",
        "/api/router/harnesses",
        cookie,
        Some(json!({
            "name": "idle-round-trip",
            "command": "agy",
            "turn_timeout_secs": 120,
            "turn_idle_timeout_secs": 45
        })),
    )
    .await?;
    assert_eq!(created.status, StatusCode::CREATED);
    assert_eq!(created.body["turn_timeout_secs"], 120);
    assert_eq!(created.body["turn_idle_timeout_secs"], 45);

    // Read-back exposes both parameters.
    let fetched = call(
        &app,
        "GET",
        "/api/router/harnesses/idle-round-trip",
        cookie,
        None,
    )
    .await?;
    assert_eq!(fetched.status, StatusCode::OK);
    assert_eq!(fetched.body["turn_timeout_secs"], 120);
    assert_eq!(fetched.body["turn_idle_timeout_secs"], 45);

    // List responses expose both parameters; unset values serialize as null.
    let listed = call(&app, "GET", "/api/router/harnesses", cookie, None).await?;
    assert_eq!(listed.status, StatusCode::OK);
    let items = listed.body.as_array().ok_or("expected array")?;
    let round_trip = items
        .iter()
        .find(|item| item["name"] == "idle-round-trip")
        .ok_or("missing harness")?;
    assert_eq!(round_trip["turn_idle_timeout_secs"], 45);
    let seeded = items
        .iter()
        .find(|item| item["name"] == "agy")
        .ok_or("missing seeded harness")?;
    assert_eq!(seeded["turn_timeout_secs"], Value::Null);
    assert_eq!(seeded["turn_idle_timeout_secs"], Value::Null);

    // Single-sided overrides are accepted (resolved/clamped at runtime).
    for body in [
        json!({ "name": "idle-only", "command": "agy", "turn_idle_timeout_secs": 30 }),
        json!({ "name": "cap-only", "command": "agy", "turn_timeout_secs": 30 }),
        // Boundary: idle == cap is allowed.
        json!({
            "name": "idle-equal-cap",
            "command": "agy",
            "turn_timeout_secs": 60,
            "turn_idle_timeout_secs": 60
        }),
    ] {
        let res = call(&app, "POST", "/api/router/harnesses", cookie, Some(body)).await?;
        assert_eq!(res.status, StatusCode::CREATED);
    }
    let idle_only = call(&app, "GET", "/api/router/harnesses/idle-only", cookie, None).await?;
    assert_eq!(idle_only.body["turn_timeout_secs"], Value::Null);
    assert_eq!(idle_only.body["turn_idle_timeout_secs"], 30);

    // Both overrides with idle > cap -> 400 with the pinned message.
    let rejected_create = call(
        &app,
        "POST",
        "/api/router/harnesses",
        cookie,
        Some(json!({
            "name": "idle-too-big",
            "command": "agy",
            "turn_timeout_secs": 60,
            "turn_idle_timeout_secs": 120
        })),
    )
    .await?;
    assert_eq!(rejected_create.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        rejected_create.body["error"],
        "turn_idle_timeout_secs must be at most turn_timeout_secs"
    );

    // idle = 0 -> 400.
    let rejected_zero = call(
        &app,
        "POST",
        "/api/router/harnesses",
        cookie,
        Some(json!({
            "name": "idle-zero",
            "command": "agy",
            "turn_idle_timeout_secs": 0
        })),
    )
    .await?;
    assert_eq!(rejected_zero.status, StatusCode::BAD_REQUEST);

    // Update: set both overrides, then clear the idle override.
    let full_put = |cap: Value, idle: Value| {
        let mut body = full_harness_put("agy", true, json!({}));
        body["turn_timeout_secs"] = cap;
        body["turn_idle_timeout_secs"] = idle;
        body
    };
    let updated = call(
        &app,
        "PUT",
        "/api/router/harnesses/idle-round-trip",
        cookie,
        Some(full_put(json!(90), json!(30))),
    )
    .await?;
    assert_eq!(updated.status, StatusCode::OK);
    assert_eq!(updated.body["turn_timeout_secs"], 90);
    assert_eq!(updated.body["turn_idle_timeout_secs"], 30);

    let cleared_idle = call(
        &app,
        "PUT",
        "/api/router/harnesses/idle-round-trip",
        cookie,
        Some(full_put(json!(90), Value::Null)),
    )
    .await?;
    assert_eq!(cleared_idle.status, StatusCode::OK);
    assert_eq!(cleared_idle.body["turn_timeout_secs"], 90);
    assert_eq!(cleared_idle.body["turn_idle_timeout_secs"], Value::Null);

    // Update with idle > cap pair -> 400 and the stored record is unchanged.
    let rejected_update = call(
        &app,
        "PUT",
        "/api/router/harnesses/idle-round-trip",
        cookie,
        Some(full_put(json!(60), json!(120))),
    )
    .await?;
    assert_eq!(rejected_update.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        rejected_update.body["error"],
        "turn_idle_timeout_secs must be at most turn_timeout_secs"
    );
    let unchanged = call(
        &app,
        "GET",
        "/api/router/harnesses/idle-round-trip",
        cookie,
        None,
    )
    .await?;
    assert_eq!(unchanged.body["turn_timeout_secs"], 90);
    assert_eq!(unchanged.body["turn_idle_timeout_secs"], Value::Null);

    // Update with idle = 0 -> 400.
    let rejected_update_zero = call(
        &app,
        "PUT",
        "/api/router/harnesses/idle-round-trip",
        cookie,
        Some(full_put(json!(90), json!(0))),
    )
    .await?;
    assert_eq!(rejected_update_zero.status, StatusCode::BAD_REQUEST);

    // Upper bound: MAX_TTL_SECS succeeds for both fields.
    let max_ttl = scomp_storage::MAX_TTL_SECS;
    let at_max = call(
        &app,
        "PUT",
        "/api/router/harnesses/idle-round-trip",
        cookie,
        Some(full_put(json!(max_ttl), json!(max_ttl))),
    )
    .await?;
    assert_eq!(at_max.status, StatusCode::OK);
    assert_eq!(at_max.body["turn_timeout_secs"], max_ttl);
    assert_eq!(at_max.body["turn_idle_timeout_secs"], max_ttl);

    // Above MAX_TTL_SECS -> 400 for both turn_timeout_secs and turn_idle_timeout_secs.
    let cap_too_large = call(
        &app,
        "PUT",
        "/api/router/harnesses/idle-round-trip",
        cookie,
        Some(full_put(json!(max_ttl + 1), Value::Null)),
    )
    .await?;
    assert_eq!(cap_too_large.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        cap_too_large.body["error"],
        format!("turn_timeout_secs must be at most {max_ttl}")
    );

    let idle_too_large = call(
        &app,
        "PUT",
        "/api/router/harnesses/idle-round-trip",
        cookie,
        Some(full_put(Value::Null, json!(max_ttl + 1))),
    )
    .await?;
    assert_eq!(idle_too_large.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        idle_too_large.body["error"],
        format!("turn_idle_timeout_secs must be at most {max_ttl}")
    );

    // Unknown-field rejection stays active around the new field.
    let mut unknown_body = full_put(json!(90), json!(30));
    unknown_body["turn_idle_timeout"] = json!(30);
    let unknown_field = call(
        &app,
        "PUT",
        "/api/router/harnesses/idle-round-trip",
        cookie,
        Some(unknown_body),
    )
    .await?;
    assert_eq!(unknown_field.status, StatusCode::UNPROCESSABLE_ENTITY);

    Ok(())
}

#[tokio::test]
async fn enabling_harness_rejects_placeholder_and_relative_vibe_home()
-> Result<(), Box<dyn std::error::Error>> {
    let app = app(&Store::open_in_memory()?)?;
    let cookie = login(&app).await?;
    let cookie = Some(cookie.as_str());

    // Seeded `vibe` starts disabled with `__VIBE_HOME_PENDING_INIT__`.
    let res = call(
        &app,
        "POST",
        "/api/router/harnesses/vibe/enable",
        cookie,
        None,
    )
    .await?;
    assert_eq!(res.status, StatusCode::BAD_REQUEST);

    // Updating a disabled row with relative VIBE_HOME is allowed (staging/fixing while disabled).
    let staged = call(
        &app,
        "PUT",
        "/api/router/harnesses/vibe",
        cookie,
        Some(full_harness_put(
            "vibe-acp",
            false,
            json!({ "VIBE_HOME": "relative/vibe" }),
        )),
    )
    .await?;
    assert_eq!(staged.status, StatusCode::OK);

    // Enabling with relative VIBE_HOME is rejected.
    let res = call(
        &app,
        "POST",
        "/api/router/harnesses/vibe/enable",
        cookie,
        None,
    )
    .await?;
    assert_eq!(res.status, StatusCode::BAD_REQUEST);

    // Creating an enabled harness with placeholder or relative VIBE_HOME is rejected.
    for env_val in [scomp_storage::VIBE_HOME_PLACEHOLDER, "relative/vibe"] {
        let res = call(
            &app,
            "POST",
            "/api/router/harnesses",
            cookie,
            Some(json!({
                "name": "bad-vibe",
                "command": "vibe-acp",
                "args": [],
                "env": { "VIBE_HOME": env_val },
                "enabled": true
            })),
        )
        .await?;
        assert_eq!(res.status, StatusCode::BAD_REQUEST);
    }

    // Updating enabled `vibe` with absolute VIBE_HOME succeeds, and enable succeeds.
    let updated = call(
        &app,
        "PUT",
        "/api/router/harnesses/vibe",
        cookie,
        Some(full_harness_put(
            "vibe-acp",
            false,
            json!({ "VIBE_HOME": "/opt/scomp-core/workspace/harnesses/vibe" }),
        )),
    )
    .await?;
    assert_eq!(updated.status, StatusCode::OK);

    let enabled = call(
        &app,
        "POST",
        "/api/router/harnesses/vibe/enable",
        cookie,
        None,
    )
    .await?;
    assert_eq!(enabled.status, StatusCode::OK);
    assert_eq!(enabled.body["enabled"], true);

    Ok(())
}

#[tokio::test]
async fn omp_harness_stays_valid_without_and_with_home_env()
-> Result<(), Box<dyn std::error::Error>> {
    let app = app(&Store::open_in_memory()?)?;
    let cookie = login(&app).await?;
    let cookie = Some(cookie.as_str());

    let initial = call(&app, "GET", "/api/router/harnesses/omp", cookie, None).await?;
    assert_eq!(initial.status, StatusCode::OK);
    assert_eq!(initial.body["enabled"], true);
    assert_eq!(initial.body["command"], "omp");
    assert_eq!(initial.body["args"], json!(["acp"]));
    assert_eq!(initial.body["env"], json!({}));

    let without_home = call(
        &app,
        "PUT",
        "/api/router/harnesses/omp",
        cookie,
        Some(full_harness_put("omp", true, json!({}))),
    )
    .await?;
    assert_eq!(without_home.status, StatusCode::OK);

    let with_home = call(
        &app,
        "PUT",
        "/api/router/harnesses/omp",
        cookie,
        Some(full_harness_put(
            "omp",
            true,
            json!({ "HOME": "/opt/scomp-core/workspace/harnesses/omp-home" }),
        )),
    )
    .await?;
    assert_eq!(with_home.status, StatusCode::OK);
    assert_eq!(with_home.body["env"], json!({ "HOME": { "set": true } }));

    let enabled = call(
        &app,
        "POST",
        "/api/router/harnesses/omp/enable",
        cookie,
        None,
    )
    .await?;
    assert_eq!(enabled.status, StatusCode::OK);
    assert_eq!(enabled.body["enabled"], true);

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
            Some(json!({ "name": name, "command": "agy", "enabled": enabled })),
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
        Some(json!({
            "strategy": "default_only",
            "default_harness": "nope",
            "allow_conversation_reroute": false,
            "classifier": { "kind": "rules", "timeout_ms": 500, "endpoint": null },
            "audit": {
                "channel_capacity": 1024,
                "drop_policy": "drop_newest",
                "block_timeout_ms": 50,
                "sinks": ["tracing_json"],
                "batch_size": 64,
                "flush_interval_ms": 500
            }
        })),
    )
    .await?;
    assert_eq!(missing_default.status, StatusCode::BAD_REQUEST);

    let disabled_default = call(
        &app,
        "PUT",
        "/api/router/config",
        cookie,
        Some(json!({
            "strategy": "default_only",
            "default_harness": "offline",
            "allow_conversation_reroute": false,
            "classifier": { "kind": "rules", "timeout_ms": 500, "endpoint": null },
            "audit": {
                "channel_capacity": 1024,
                "drop_policy": "drop_newest",
                "block_timeout_ms": 50,
                "sinks": ["tracing_json"],
                "batch_size": 64,
                "flush_interval_ms": 500
            }
        })),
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
            "default_harness": null,
            "allow_conversation_reroute": false,
            "classifier": { "kind": "external_http", "timeout_ms": 250, "endpoint": null },
            "audit": {
                "channel_capacity": 1024,
                "drop_policy": "drop_newest",
                "block_timeout_ms": 50,
                "sinks": ["tracing_json"],
                "batch_size": 64,
                "flush_interval_ms": 500
            }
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
        Some(full_harness_put("agy", false, json!({}))),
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
            "match_domains": ["code"],
            "match_keywords": ["refactor"],
            "match_mime_types": ["text/rust"],
            "target_harness": "primary",
            "fallback_harnesses": [],
            "timeout_secs": 90,
            "permission_override": "allow"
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
        Some(json!({
            "strategy": "capability_first",
            "default_harness": null,
            "allow_conversation_reroute": false,
            "classifier": { "kind": "rules", "timeout_ms": 500, "endpoint": null },
            "audit": {
                "channel_capacity": 1024,
                "drop_policy": "drop_newest",
                "block_timeout_ms": 50,
                "sinks": ["tracing_json"],
                "batch_size": 64,
                "flush_interval_ms": 500
            }
        })),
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
            "command": "agy",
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
            "command": "agy",
            "turn_timeout_secs": u64::MAX
        })),
    )
    .await?;
    assert_eq!(bad_timeout.status, StatusCode::BAD_REQUEST);

    Ok(())
}

#[tokio::test]
async fn harness_env_redaction_and_write_only_preservation()
-> Result<(), Box<dyn std::error::Error>> {
    let store = Store::open_in_memory()?;
    let app = app(&store)?;
    let cookie = login(&app).await?;
    let cookie = Some(cookie.as_str());

    let created = call(
        &app,
        "POST",
        "/api/router/harnesses",
        cookie,
        Some(json!({
            "name": "sec-harness",
            "command": "agy",
            "env": {
                "API_KEY": "sk-live-secret",
                "LOG_LEVEL": "info",
                "REMOVE_ME": "stale-secret"
            }
        })),
    )
    .await?;
    assert_eq!(created.status, StatusCode::CREATED);
    let expected_initial_redacted = json!({
        "API_KEY": { "set": true },
        "LOG_LEVEL": { "set": true },
        "REMOVE_ME": { "set": true }
    });
    assert_eq!(created.body["env"], expected_initial_redacted);
    assert!(!created.body.to_string().contains("sk-live-secret"));

    // Both GET single and GET list redact env values.
    let fetched = call(
        &app,
        "GET",
        "/api/router/harnesses/sec-harness",
        cookie,
        None,
    )
    .await?;
    assert_eq!(fetched.status, StatusCode::OK);
    assert_eq!(fetched.body["env"], expected_initial_redacted);
    assert!(!fetched.body.to_string().contains("sk-live-secret"));

    let listed = call(&app, "GET", "/api/router/harnesses", cookie, None).await?;
    assert_eq!(listed.status, StatusCode::OK);
    let sec_entry = listed
        .body
        .as_array()
        .ok_or("expected array")?
        .iter()
        .find(|item| item["name"] == "sec-harness")
        .ok_or("expected sec-harness in list")?;
    assert_eq!(sec_entry["env"], expected_initial_redacted);
    assert!(!listed.body.to_string().contains("sk-live-secret"));

    // Omitting "env" on a full PUT preserves all existing secrets without wiping them.
    let omitted_env_put = call(
        &app,
        "PUT",
        "/api/router/harnesses/sec-harness",
        cookie,
        Some(json!({
            "command": "omp",
            "args": [],
            "enabled": true,
            "workdir": null,
            "turn_timeout_secs": null,
            "permission_default": null,
            "capabilities": {},
            "health_check": {}
        })),
    )
    .await?;
    assert_eq!(omitted_env_put.status, StatusCode::OK);
    assert_eq!(omitted_env_put.body["env"], expected_initial_redacted);
    let stored_after_omit = store
        .harness_get("sec-harness")?
        .ok_or("expected harness to exist")?;
    assert_eq!(
        stored_after_omit.env.get("API_KEY").map(String::as_str),
        Some("sk-live-secret")
    );
    assert_eq!(
        stored_after_omit.env.get("REMOVE_ME").map(String::as_str),
        Some("stale-secret")
    );

    // Explicit PUT preserving all secrets via {"set": true} also keeps existing values intact.
    let preserve_all_put = call(
        &app,
        "PUT",
        "/api/router/harnesses/sec-harness",
        cookie,
        Some(full_harness_put(
            "omp",
            true,
            json!({
                "API_KEY": { "set": true },
                "LOG_LEVEL": { "set": true },
                "REMOVE_ME": { "set": true }
            }),
        )),
    )
    .await?;
    assert_eq!(preserve_all_put.status, StatusCode::OK);
    assert_eq!(preserve_all_put.body["env"], expected_initial_redacted);
    let stored_after_preserve = store
        .harness_get("sec-harness")?
        .ok_or("expected harness to exist")?;
    assert_eq!(
        stored_after_preserve.env.get("API_KEY").map(String::as_str),
        Some("sk-live-secret")
    );
    assert_eq!(
        stored_after_preserve
            .env
            .get("REMOVE_ME")
            .map(String::as_str),
        Some("stale-secret")
    );

    // PUT with {"set": true} preserves API_KEY, updates LOG_LEVEL, adds ADDED, removes REMOVE_ME.
    let selective_put = call(
        &app,
        "PUT",
        "/api/router/harnesses/sec-harness",
        cookie,
        Some(json!({
            "command": "omp",
            "args": [],
            "env": {
                "API_KEY": { "set": true },
                "LOG_LEVEL": "debug",
                "ADDED": "new-secret"
            },
            "enabled": true,
            "workdir": null,
            "turn_timeout_secs": null,
            "permission_default": null,
            "capabilities": {},
            "health_check": {}
        })),
    )
    .await?;
    assert_eq!(selective_put.status, StatusCode::OK);
    assert_eq!(
        selective_put.body["env"],
        json!({
            "API_KEY": { "set": true },
            "LOG_LEVEL": { "set": true },
            "ADDED": { "set": true }
        })
    );
    assert!(!selective_put.body.to_string().contains("sk-live-secret"));
    assert!(!selective_put.body.to_string().contains("new-secret"));

    let stored_after_selective = store
        .harness_get("sec-harness")?
        .ok_or("expected harness to exist")?;
    assert_eq!(
        stored_after_selective
            .env
            .get("API_KEY")
            .map(String::as_str),
        Some("sk-live-secret")
    );
    assert_eq!(
        stored_after_selective
            .env
            .get("LOG_LEVEL")
            .map(String::as_str),
        Some("debug")
    );
    assert_eq!(
        stored_after_selective.env.get("ADDED").map(String::as_str),
        Some("new-secret")
    );
    assert!(!stored_after_selective.env.contains_key("REMOVE_ME"));

    // Preserving an unknown key or passing set=false is rejected with 400 Bad Request.
    let unknown_preserve = call(
        &app,
        "PUT",
        "/api/router/harnesses/sec-harness",
        cookie,
        Some(json!({
            "command": "omp",
            "args": [],
            "env": { "MISSING": { "set": true } },
            "enabled": true,
            "workdir": null,
            "turn_timeout_secs": null,
            "permission_default": null,
            "capabilities": {},
            "health_check": {}
        })),
    )
    .await?;
    assert_eq!(unknown_preserve.status, StatusCode::BAD_REQUEST);

    let false_marker = call(
        &app,
        "PUT",
        "/api/router/harnesses/sec-harness",
        cookie,
        Some(json!({
            "command": "omp",
            "args": [],
            "env": { "API_KEY": { "set": false } },
            "enabled": true,
            "workdir": null,
            "turn_timeout_secs": null,
            "permission_default": null,
            "capabilities": {},
            "health_check": {}
        })),
    )
    .await?;
    assert_eq!(false_marker.status, StatusCode::BAD_REQUEST);

    // Explicit empty env object clears stored env entries.
    let cleared = call(
        &app,
        "PUT",
        "/api/router/harnesses/sec-harness",
        cookie,
        Some(json!({
            "command": "omp",
            "args": [],
            "env": {},
            "enabled": true,
            "workdir": null,
            "turn_timeout_secs": null,
            "permission_default": null,
            "capabilities": {},
            "health_check": {}
        })),
    )
    .await?;
    assert_eq!(cleared.status, StatusCode::OK);
    assert_eq!(cleared.body["env"], json!({}));
    assert!(
        store
            .harness_get("sec-harness")?
            .ok_or("expected harness to exist")?
            .env
            .is_empty()
    );

    Ok(())
}

#[tokio::test]
async fn harness_input_validation_and_spawn_hardening() -> Result<(), Box<dyn std::error::Error>> {
    let app = app(&Store::open_in_memory()?)?;
    let cookie = login(&app).await?;
    let cookie = Some(cookie.as_str());

    let too_long_cmd = "a".repeat(257);
    let too_long_entry = "x".repeat(129);
    let too_long_arg = "x".repeat(1025);
    let too_long_workdir = "/tmp/".to_owned() + &"a".repeat(4096);
    let too_long_env_val = "v".repeat(4097);
    let too_many_items: Vec<String> = (0..65).map(|i| format!("item-{i}")).collect();
    let too_many_env: serde_json::Map<String, Value> = (0..65)
        .map(|i| (format!("VAR_{i}"), Value::String("1".to_owned())))
        .collect();

    let bad_payloads = vec![
        // Blank and >256-char commands
        json!({ "name": "h1", "command": "" }),
        json!({ "name": "h1", "command": "   " }),
        json!({ "name": "h1", "command": too_long_cmd }),
        json!({ "name": "h1", "command": "cmd\0bad" }),
        // Blank, invalid, whitespace-colliding duplicate, NUL, and disallowed env keys/values
        json!({ "name": "h1", "command": "agy", "env": { "": "1" } }),
        json!({ "name": "h1", "command": "agy", "env": { "   ": "1" } }),
        json!({ "name": "h1", "command": "agy", "env": { "FOO": "1", " FOO ": "2" } }),
        json!({ "name": "h1", "command": "agy", "env": { "BAD=KEY": "1" } }),
        json!({ "name": "h1", "command": "agy", "env": { "BAD KEY": "1" } }),
        json!({ "name": "h1", "command": "agy", "env": { "123BAD": "1" } }),
        json!({ "name": "h1", "command": "agy", "env": { "FOO\0BAR": "1" } }),
        json!({ "name": "h1", "command": "agy", "env": { "FOO": "val\0bad" } }),
        json!({ "name": "h1", "command": "agy", "env": { "FOO": too_long_env_val } }),
        json!({ "name": "h1", "command": "agy", "env": { "LD_PRELOAD": "/tmp/evil.so" } }),
        json!({ "name": "h1", "command": "agy", "env": { "LD_LIBRARY_PATH": "/tmp" } }),
        json!({ "name": "h1", "command": "agy", "env": { "DYLD_INSERT_LIBRARIES": "/tmp/evil.dylib" } }),
        json!({ "name": "h1", "command": "agy", "env": Value::Object(too_many_env) }),
        // NUL and bounds on workdir & args
        json!({ "name": "h1", "command": "agy", "workdir": "/tmp\0bad" }),
        json!({ "name": "h1", "command": "agy", "workdir": too_long_workdir }),
        json!({ "name": "h1", "command": "agy", "args": [""] }),
        json!({ "name": "h1", "command": "agy", "args": ["   "] }),
        json!({ "name": "h1", "command": "agy", "args": ["arg\0bad"] }),
        json!({ "name": "h1", "command": "agy", "args": [too_long_arg] }),
        json!({ "name": "h1", "command": "agy", "args": too_many_items }),
        // Zero values on positive capability/health-check fields
        json!({ "name": "h1", "command": "agy", "capabilities": { "max_concurrent_sessions": 0 } }),
        json!({ "name": "h1", "command": "agy", "health_check": { "interval_secs": 0 } }),
        json!({ "name": "h1", "command": "agy", "health_check": { "failure_threshold": 0 } }),
        json!({ "name": "h1", "command": "agy", "health_check": { "cooldown_secs": 0 } }),
        // Capability list normalization failures
        json!({ "name": "h1", "command": "agy", "capabilities": { "domains": [""] } }),
        json!({ "name": "h1", "command": "agy", "capabilities": { "domains": ["code", " code "] } }),
        json!({ "name": "h1", "command": "agy", "capabilities": { "tags": ["fast", "FAST"] } }),
        json!({ "name": "h1", "command": "agy", "capabilities": { "languages": ["   "] } }),
        json!({ "name": "h1", "command": "agy", "capabilities": { "languages": [too_long_entry] } }),
        json!({ "name": "h1", "command": "agy", "capabilities": { "domains": too_many_items } }),
    ];

    for payload in bad_payloads {
        let res = call(&app, "POST", "/api/router/harnesses", cookie, Some(payload)).await?;
        assert_eq!(res.status, StatusCode::BAD_REQUEST);
    }

    // Valid trimmed capabilities and repeated CLI args (-v, -v) are accepted and normalized.
    let normalized = call(
        &app,
        "POST",
        "/api/router/harnesses",
        cookie,
        Some(json!({
            "name": "norm-harness",
            "command": "  agy  ",
            "args": [" -v ", " -v "],
            "capabilities": {
                "domains": [" code "],
                "tags": [" fast "],
                "languages": [" rust "]
            }
        })),
    )
    .await?;
    assert_eq!(normalized.status, StatusCode::CREATED);
    assert_eq!(normalized.body["command"], "agy");
    assert_eq!(normalized.body["args"], json!(["-v", "-v"]));
    assert_eq!(normalized.body["capabilities"]["domains"], json!(["code"]));
    assert_eq!(normalized.body["capabilities"]["tags"], json!(["fast"]));
    assert_eq!(
        normalized.body["capabilities"]["languages"],
        json!(["rust"])
    );

    Ok(())
}

#[tokio::test]
async fn router_config_audit_and_classifier_validation() -> Result<(), Box<dyn std::error::Error>> {
    let app = app(&Store::open_in_memory()?)?;
    let cookie = login(&app).await?;
    let cookie = Some(cookie.as_str());

    // Partial PUT missing required fields -> 422
    let partial_cfg = call(
        &app,
        "PUT",
        "/api/router/config",
        cookie,
        Some(json!({ "strategy": "capability_first" })),
    )
    .await?;
    assert_eq!(partial_cfg.status, StatusCode::UNPROCESSABLE_ENTITY);

    // Zero values on audit.* and classifier.timeout_ms, empty/duplicate audit.sinks -> 400
    let mut bad_configs = Vec::new();
    for field in [
        "channel_capacity",
        "block_timeout_ms",
        "batch_size",
        "flush_interval_ms",
    ] {
        let mut cfg = full_config_put("capability_first", None);
        cfg["audit"][field] = json!(0);
        bad_configs.push(cfg);
    }

    let mut empty_sinks = full_config_put("capability_first", None);
    empty_sinks["audit"]["sinks"] = json!([]);
    bad_configs.push(empty_sinks);

    let mut dup_sinks = full_config_put("capability_first", None);
    dup_sinks["audit"]["sinks"] = json!(["tracing_json", "tracing_json"]);
    bad_configs.push(dup_sinks);

    let mut zero_cls_timeout = full_config_put("capability_first", None);
    zero_cls_timeout["classifier"]["timeout_ms"] = json!(0);
    bad_configs.push(zero_cls_timeout);

    let mut composite_missing_ep = full_config_put("capability_first", None);
    composite_missing_ep["classifier"] = json!({
        "kind": "composite",
        "timeout_ms": 200,
        "endpoint": null
    });
    bad_configs.push(composite_missing_ep);

    let mut composite_blank_ep = full_config_put("capability_first", None);
    composite_blank_ep["classifier"] = json!({
        "kind": "composite",
        "timeout_ms": 200,
        "endpoint": "   "
    });
    bad_configs.push(composite_blank_ep);

    let too_long_url = "https://classifier.internal/".to_owned() + &"a".repeat(2048);
    for bad_ep in [
        "ftp://classifier.internal/classify",
        "http://",
        "http://:8080/classify",
        "http://user:secret@classifier.internal/classify",
        "http://169.254.169.254/latest/meta-data",
        "http://[fe80::1]/classify",
        "http://[::ffff:169.254.169.254]/latest",
        "http://0.0.0.0:8080/classify",
        "http://[::]:8080/classify",
        "https://classifier.internal/has space",
        too_long_url.as_str(),
    ] {
        let mut cfg = full_config_put("capability_first", None);
        cfg["classifier"] = json!({
            "kind": "external_http",
            "timeout_ms": 200,
            "endpoint": bad_ep
        });
        bad_configs.push(cfg);
    }

    for cfg in bad_configs {
        let res = call(&app, "PUT", "/api/router/config", cookie, Some(cfg)).await?;
        assert_eq!(res.status, StatusCode::BAD_REQUEST);
    }

    Ok(())
}

#[tokio::test]
async fn router_rules_list_ordering_404_and_validation() -> Result<(), Box<dyn std::error::Error>> {
    let app = app(&Store::open_in_memory()?)?;
    let cookie = login(&app).await?;
    let cookie = Some(cookie.as_str());

    for (name, enabled) in [("h-main", true), ("h-fb", true), ("h-off", false)] {
        let res = call(
            &app,
            "POST",
            "/api/router/harnesses",
            cookie,
            Some(json!({ "name": name, "command": "agy", "enabled": enabled })),
        )
        .await?;
        assert_eq!(res.status, StatusCode::CREATED);
    }

    // Create rules out of order to verify authenticated GET /api/router/rules ordering.
    for (id, pos) in [("rule-b", 10), ("rule-a", 10), ("rule-top", 1)] {
        let res = call(
            &app,
            "POST",
            "/api/router/rules",
            cookie,
            Some(json!({
                "id": id,
                "position": pos,
                "match_domains": [" code "],
                "match_keywords": [" refactor "],
                "match_mime_types": [" text/rust "],
                "target_harness": "h-main",
                "fallback_harnesses": ["h-fb"]
            })),
        )
        .await?;
        assert_eq!(res.status, StatusCode::CREATED);
        assert_eq!(res.body["match_domains"], json!(["code"]));
        assert_eq!(res.body["match_keywords"], json!(["refactor"]));
        assert_eq!(res.body["match_mime_types"], json!(["text/rust"]));
    }

    let listed = call(&app, "GET", "/api/router/rules", cookie, None).await?;
    assert_eq!(listed.status, StatusCode::OK);
    assert_eq!(listed.cache_control.as_deref(), Some("no-store"));
    let ids: Vec<&str> = listed
        .body
        .as_array()
        .ok_or("expected array")?
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(
        ids,
        vec![
            "system-ask-agent",
            "system-mcp-clarify",
            "system-mcp-forget",
            "system-mcp-note",
            "system-mcp-recall",
            "system-mcp-search",
            "system-mcp-ship",
            "rule-top",
            "rule-a",
            "rule-b",
        ]
    );

    // 404 on GET / PUT / DELETE for missing rule ID
    let missing_get = call(&app, "GET", "/api/router/rules/missing-rule", cookie, None).await?;
    assert_eq!(missing_get.status, StatusCode::NOT_FOUND);

    let missing_put = call(
        &app,
        "PUT",
        "/api/router/rules/missing-rule",
        cookie,
        Some(full_rule_put(1, "h-main", json!([]))),
    )
    .await?;
    assert_eq!(missing_put.status, StatusCode::NOT_FOUND);

    let missing_del = call(
        &app,
        "DELETE",
        "/api/router/rules/missing-rule",
        cookie,
        None,
    )
    .await?;
    assert_eq!(missing_del.status, StatusCode::NOT_FOUND);

    // POST validation errors -> 400
    let too_long_entry = "k".repeat(129);
    let too_many_entries: Vec<String> = (0..65).map(|i| format!("kw-{i}")).collect();
    for bad_post in [
        json!({ "id": "bad rule!", "target_harness": "h-main" }),
        json!({ "id": "r-bad", "target_harness": "" }),
        json!({ "id": "r-bad", "target_harness": "   " }),
        json!({ "id": "r-bad", "target_harness": "h-main", "fallback_harnesses": [""] }),
        json!({ "id": "r-bad", "target_harness": "h-main", "fallback_harnesses": ["   "] }),
        json!({ "id": "r-bad", "target_harness": "h-main", "fallback_harnesses": ["h-fb", "h-fb"] }),
        json!({ "id": "r-bad", "target_harness": "h-main", "match_keywords": [""] }),
        json!({ "id": "r-bad", "target_harness": "h-main", "match_domains": ["code", "CODE"] }),
        json!({ "id": "r-bad", "target_harness": "h-main", "match_mime_types": [too_long_entry] }),
        json!({ "id": "r-bad", "target_harness": "h-main", "match_keywords": too_many_entries }),
    ] {
        let res = call(&app, "POST", "/api/router/rules", cookie, Some(bad_post)).await?;
        assert_eq!(res.status, StatusCode::BAD_REQUEST);
    }

    // Partial PUT on rule -> 422
    let partial_rule_put = call(
        &app,
        "PUT",
        "/api/router/rules/rule-top",
        cookie,
        Some(json!({ "target_harness": "h-main" })),
    )
    .await?;
    assert_eq!(partial_rule_put.status, StatusCode::UNPROCESSABLE_ENTITY);

    // Invalid PUT payloads on existing rule -> 400
    let mut zero_timeout_put = full_rule_put(1, "h-main", json!([]));
    zero_timeout_put["timeout_secs"] = json!(0);
    for bad_put in [
        full_rule_put(1, "", json!([])),
        full_rule_put(1, "unknown", json!([])),
        full_rule_put(1, "h-off", json!([])),
        full_rule_put(1, "h-main", json!(["h-main"])),
        full_rule_put(1, "h-main", json!(["h-off"])),
        full_rule_put(1, "h-main", json!(["h-fb", "h-fb"])),
        zero_timeout_put,
    ] {
        let res = call(
            &app,
            "PUT",
            "/api/router/rules/rule-top",
            cookie,
            Some(bad_put),
        )
        .await?;
        assert_eq!(res.status, StatusCode::BAD_REQUEST);
    }

    Ok(())
}

#[tokio::test]
async fn system_router_rules_are_readable_but_forbidden_to_edit_or_delete()
-> Result<(), Box<dyn std::error::Error>> {
    let store = Store::open_in_memory()?;
    let app = app(&store)?;
    let cookie = login(&app).await?;

    // Create a harness via API.
    let res = call(
        &app,
        "POST",
        "/api/router/harnesses",
        Some(&cookie),
        Some(json!({ "name": "h-sys", "command": "agy" })),
    )
    .await?;
    assert_eq!(res.status, StatusCode::CREATED);

    // Seed a system rule in storage and a personal rule via API.
    store.router_rule_create_with_origin(
        "sys-proc",
        scomp_storage::RuleOrigin::System,
        &scomp_storage::RouterRuleInput {
            execution_mode: scomp_storage::ExecutionMode::AcpRoute,
            position: 0,
            match_domains: vec!["memory".to_owned()],
            match_keywords: vec![],
            match_mime_types: vec![],
            target_harness: Some("h-sys".to_owned()),
            fallback_harnesses: vec![],
            timeout_secs: None,
            permission_override: None,
        },
    )?;

    let created_user = call(
        &app,
        "POST",
        "/api/router/rules",
        Some(&cookie),
        Some(json!({ "id": "user-proc", "position": 1, "target_harness": "h-sys" })),
    )
    .await?;
    assert_eq!(created_user.status, StatusCode::CREATED);
    assert_eq!(created_user.body["origin"], "user");
    assert_eq!(created_user.body["execution_mode"], "acp_route");

    // Clients cannot forge `"origin": "system"` or `"execution_mode": "mcp_direct"` on POST or PUT (rejected with 422).
    let forged_post = call(
        &app,
        "POST",
        "/api/router/rules",
        Some(&cookie),
        Some(json!({ "id": "forged-sys", "origin": "system", "position": 2, "target_harness": "h-sys" })),
    )
    .await?;
    assert_eq!(forged_post.status, StatusCode::UNPROCESSABLE_ENTITY);

    let forged_mode_post = call(
        &app,
        "POST",
        "/api/router/rules",
        Some(&cookie),
        Some(json!({ "id": "forged-mcp", "execution_mode": "mcp_direct", "position": 2, "target_harness": "h-sys" })),
    )
    .await?;
    assert_eq!(forged_mode_post.status, StatusCode::UNPROCESSABLE_ENTITY);

    let mut forged_put_body = full_rule_put(2, "h-sys", json!([]));
    forged_put_body["origin"] = json!("system");
    let forged_put = call(
        &app,
        "PUT",
        "/api/router/rules/user-proc",
        Some(&cookie),
        Some(forged_put_body),
    )
    .await?;
    assert_eq!(forged_put.status, StatusCode::UNPROCESSABLE_ENTITY);

    let mut forged_mode_put_body = full_rule_put(2, "h-sys", json!([]));
    forged_mode_put_body["execution_mode"] = json!("mcp_direct");
    let forged_mode_put = call(
        &app,
        "PUT",
        "/api/router/rules/user-proc",
        Some(&cookie),
        Some(forged_mode_put_body),
    )
    .await?;
    assert_eq!(forged_mode_put.status, StatusCode::UNPROCESSABLE_ENTITY);

    // All 9 rules are readable in position ASC, id ASC order: sys-proc, system-ask-agent,
    // the two user-origin acp_route rows seeded by migration 0007 (system-mcp-clarify at
    // index 2, system-mcp-ship at index 7), the 4 system-origin seeded system-mcp-* rows,
    // and user-proc.
    let list = call(&app, "GET", "/api/router/rules", Some(&cookie), None).await?;
    assert_eq!(list.status, StatusCode::OK);
    let rules = list.body.as_array().ok_or("expected array")?;
    assert_eq!(rules.len(), 9);
    assert_eq!(rules[0]["id"], "sys-proc");
    assert_eq!(rules[0]["origin"], "system");
    assert_eq!(rules[0]["execution_mode"], "acp_route");
    assert_eq!(rules[1]["id"], "system-ask-agent");
    assert_eq!(rules[1]["origin"], "user");
    assert_eq!(rules[1]["execution_mode"], "acp_route");
    // Migration 0007 seeds system-mcp-clarify/system-mcp-ship with origin = 'user'
    // (coordinator decision D1): readable and editable like any user rule, targeting
    // the fresh-DB default harness "agy".
    assert_eq!(rules[2]["id"], "system-mcp-clarify");
    assert_eq!(rules[2]["origin"], "user");
    assert_eq!(rules[2]["execution_mode"], "acp_route");
    assert_eq!(rules[2]["position"], 0);
    assert_eq!(rules[2]["match_keywords"], json!(["clarify"]));
    assert_eq!(rules[2]["match_domains"], json!([]));
    assert_eq!(rules[2]["match_mime_types"], json!([]));
    assert_eq!(rules[2]["target_harness"], "agy");
    assert_eq!(rules[2]["fallback_harnesses"], json!([]));
    assert_eq!(rules[2]["timeout_secs"], Value::Null);
    assert_eq!(rules[2]["permission_override"], Value::Null);
    for (idx, expected_id) in [
        "system-mcp-forget",
        "system-mcp-note",
        "system-mcp-recall",
        "system-mcp-search",
    ]
    .iter()
    .enumerate()
    {
        let rule = &rules[idx + 3];
        assert_eq!(rule["id"], *expected_id);
        assert_eq!(rule["origin"], "system");
        assert_eq!(rule["execution_mode"], "mcp_direct");
        assert_eq!(rule["target_harness"], Value::Null);
        assert_eq!(rule["fallback_harnesses"], json!([]));
    }
    assert_eq!(rules[7]["id"], "system-mcp-ship");
    assert_eq!(rules[7]["origin"], "user");
    assert_eq!(rules[7]["execution_mode"], "acp_route");
    assert_eq!(rules[7]["position"], 0);
    assert_eq!(rules[7]["match_keywords"], json!(["ship"]));
    assert_eq!(rules[7]["match_domains"], json!([]));
    assert_eq!(rules[7]["match_mime_types"], json!([]));
    assert_eq!(rules[7]["target_harness"], "agy");
    assert_eq!(rules[7]["fallback_harnesses"], json!([]));
    assert_eq!(rules[7]["timeout_secs"], Value::Null);
    assert_eq!(rules[7]["permission_override"], Value::Null);
    assert_eq!(rules[8]["id"], "user-proc");
    assert_eq!(rules[8]["origin"], "user");
    assert_eq!(rules[8]["execution_mode"], "acp_route");

    let get_sys = call(
        &app,
        "GET",
        "/api/router/rules/sys-proc",
        Some(&cookie),
        None,
    )
    .await?;
    assert_eq!(get_sys.status, StatusCode::OK);
    assert_eq!(get_sys.body["origin"], "system");
    assert_eq!(get_sys.body["execution_mode"], "acp_route");

    // Editing or deleting any system rule (including seeded system-mcp-*) returns 403 Forbidden.
    // The two migration-0007 rows (system-mcp-clarify/system-mcp-ship) are user-origin per
    // decision D1, so they are deliberately NOT in this loop — they remain editable.
    for sys_id in [
        "sys-proc",
        "system-mcp-forget",
        "system-mcp-note",
        "system-mcp-recall",
        "system-mcp-search",
    ] {
        let put_sys = call(
            &app,
            "PUT",
            &format!("/api/router/rules/{sys_id}"),
            Some(&cookie),
            Some(json!({
                "position": 10,
                "match_domains": [],
                "match_keywords": [],
                "match_mime_types": [],
                "target_harness": "h-sys",
                "fallback_harnesses": [],
                "timeout_secs": null,
                "permission_override": null
            })),
        )
        .await?;
        assert_eq!(put_sys.status, StatusCode::FORBIDDEN);

        let del_sys = call(
            &app,
            "DELETE",
            &format!("/api/router/rules/{sys_id}"),
            Some(&cookie),
            None,
        )
        .await?;
        assert_eq!(del_sys.status, StatusCode::FORBIDDEN);
    }

    // Verify the system rules remained completely unchanged after rejected PUT/DELETE.
    let after_sys = call(
        &app,
        "GET",
        "/api/router/rules/sys-proc",
        Some(&cookie),
        None,
    )
    .await?;
    assert_eq!(after_sys.status, StatusCode::OK);
    assert_eq!(after_sys.body["origin"], "system");
    assert_eq!(after_sys.body["execution_mode"], "acp_route");
    assert_eq!(after_sys.body["position"], 0);
    assert_eq!(after_sys.body["match_domains"], json!(["memory"]));

    for mcp_id in [
        "system-mcp-forget",
        "system-mcp-note",
        "system-mcp-recall",
        "system-mcp-search",
    ] {
        let after_mcp = call(
            &app,
            "GET",
            &format!("/api/router/rules/{mcp_id}"),
            Some(&cookie),
            None,
        )
        .await?;
        assert_eq!(after_mcp.status, StatusCode::OK);
        assert_eq!(after_mcp.body["origin"], "system");
        assert_eq!(after_mcp.body["execution_mode"], "mcp_direct");
        assert_eq!(after_mcp.body["target_harness"], Value::Null);
        assert_eq!(after_mcp.body["fallback_harnesses"], json!([]));
        assert_eq!(after_mcp.body["position"], 0);
        assert_eq!(after_mcp.body["match_domains"], json!(["memory"]));
    }

    // Deleting the personal rule succeeds.
    let del_user = call(
        &app,
        "DELETE",
        "/api/router/rules/user-proc",
        Some(&cookie),
        None,
    )
    .await?;
    assert_eq!(del_user.status, StatusCode::NO_CONTENT);

    Ok(())
}

#[tokio::test]
async fn harness_options_and_command_workdir_constraints() -> Result<(), Box<dyn std::error::Error>>
{
    let base_dir = tempfile::tempdir()?;
    let outside_dir = tempfile::tempdir()?;
    std::fs::create_dir_all(base_dir.path().join("sub/agent"))?;
    std::fs::create_dir_all(base_dir.path().join("nested"))?;
    std::fs::write(base_dir.path().join("regular-file"), b"hello")?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside_dir.path(), base_dir.path().join("escape_link"))?;

    let canonical_base = std::fs::canonicalize(base_dir.path())?;
    let app = app_with_workdir(&Store::open_in_memory()?, base_dir.path().to_path_buf())?;
    let cookie = login(&app).await?;
    let cookie = Some(cookie.as_str());

    // GET /api/router/harness-options returns allowlist, canonical base_workdir, and default_workdir.
    let options = call(&app, "GET", "/api/router/harness-options", cookie, None).await?;
    assert_eq!(options.status, StatusCode::OK);
    assert_eq!(options.cache_control.as_deref(), Some("no-store"));
    assert_eq!(
        options.body["allowed_commands"],
        json!(SUPPORTED_HARNESS_COMMANDS)
    );
    assert_eq!(
        options.body["base_workdir"],
        json!(canonical_base.to_string_lossy().as_ref())
    );
    assert_eq!(
        options.body["default_workdir"],
        json!(DEFAULT_HARNESS_WORKDIR)
    );

    // Seed a valid harness for PUT tests.
    let seed = call(
        &app,
        "POST",
        "/api/router/harnesses",
        cookie,
        Some(json!({ "name": "constrained", "command": "agy" })),
    )
    .await?;
    assert_eq!(seed.status, StatusCode::CREATED);

    // Unsupported commands are rejected on both POST and PUT with 400 listing allowed commands.
    for bad_cmd in ["claude", "/bin/sh", "agy --flag"] {
        let post_bad = call(
            &app,
            "POST",
            "/api/router/harnesses",
            cookie,
            Some(json!({ "name": "bad-cmd", "command": bad_cmd })),
        )
        .await?;
        assert_eq!(post_bad.status, StatusCode::BAD_REQUEST);
        let post_err = post_bad.body["error"].as_str().ok_or("error string")?;
        assert!(post_err.contains("agy"), "unexpected error: {post_err}");
        assert!(post_err.contains("omp"), "unexpected error: {post_err}");

        let put_bad = call(
            &app,
            "PUT",
            "/api/router/harnesses/constrained",
            cookie,
            Some(full_harness_put(bad_cmd, true, json!({}))),
        )
        .await?;
        assert_eq!(put_bad.status, StatusCode::BAD_REQUEST);
        let put_err = put_bad.body["error"].as_str().ok_or("error string")?;
        assert!(put_err.contains("agy"), "unexpected error: {put_err}");
        assert!(put_err.contains("omp"), "unexpected error: {put_err}");
    }

    // Harness name "options" is allowed since options moved to /api/router/harness-options.
    let options_harness = call(
        &app,
        "POST",
        "/api/router/harnesses",
        cookie,
        Some(json!({ "name": "options", "command": "agy" })),
    )
    .await?;
    assert_eq!(options_harness.status, StatusCode::CREATED);
    let fetched_options_harness =
        call(&app, "GET", "/api/router/harnesses/options", cookie, None).await?;
    assert_eq!(fetched_options_harness.status, StatusCode::OK);
    assert_eq!(fetched_options_harness.body["name"], "options");

    // Valid workdir inputs: ".", "", null -> stored as null; relative subpaths -> normalized.
    for (idx, (raw_workdir, expected)) in [
        (json!("."), Value::Null),
        (json!(""), Value::Null),
        (Value::Null, Value::Null),
        (json!("sub/agent"), json!("sub/agent")),
        (json!("./nested"), json!("nested")),
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("wd-ok-{idx}");
        let post_ok = call(
            &app,
            "POST",
            "/api/router/harnesses",
            cookie,
            Some(json!({
                "name": name,
                "command": "omp",
                "workdir": raw_workdir,
            })),
        )
        .await?;
        assert_eq!(post_ok.status, StatusCode::CREATED);
        assert_eq!(post_ok.body["workdir"], expected);

        let mut put_body = full_harness_put("agy", true, json!({}));
        put_body["workdir"] = raw_workdir;
        let put_ok = call(
            &app,
            "PUT",
            "/api/router/harnesses/constrained",
            cookie,
            Some(put_body),
        )
        .await?;
        assert_eq!(put_ok.status, StatusCode::OK);
        assert_eq!(put_ok.body["workdir"], expected);
    }

    // Invalid workdir inputs: absolute, traversal, NUL, regular file, and symlink escapes.
    let mut bad_workdirs = vec![
        "/etc",
        "../outside",
        "sub/../../outside",
        "sub\0bad",
        "regular-file",
    ];
    #[cfg(unix)]
    bad_workdirs.extend(["escape_link", "escape_link/child"]);

    for bad_wd in bad_workdirs {
        let post_bad = call(
            &app,
            "POST",
            "/api/router/harnesses",
            cookie,
            Some(json!({
                "name": "wd-bad",
                "command": "agy",
                "workdir": bad_wd,
            })),
        )
        .await?;
        assert_eq!(
            post_bad.status,
            StatusCode::BAD_REQUEST,
            "expected POST 400 for workdir {bad_wd:?}, got {}",
            post_bad.body
        );

        let mut put_body = full_harness_put("agy", true, json!({}));
        put_body["workdir"] = json!(bad_wd);
        let put_bad = call(
            &app,
            "PUT",
            "/api/router/harnesses/constrained",
            cookie,
            Some(put_body),
        )
        .await?;
        assert_eq!(
            put_bad.status,
            StatusCode::BAD_REQUEST,
            "expected PUT 400 for workdir {bad_wd:?}, got {}",
            put_bad.body
        );
    }

    Ok(())
}

#[tokio::test]
async fn harness_model_round_trip_and_legacy_command_preservation()
-> Result<(), Box<dyn std::error::Error>> {
    let store = Store::open_in_memory()?;
    store.harness_create(
        "legacy",
        &scomp_storage::HarnessInput {
            command: "/tmp/fake-acp-agent".to_owned(),
            model: Some("legacy-model".to_owned()),
            args: vec!["--stdio".to_owned()],
            env: Default::default(),
            enabled: true,
            workdir: None,
            turn_timeout_secs: None,
            turn_idle_timeout_secs: None,
            permission_default: None,
            capabilities: Default::default(),
            health_check: Default::default(),
        },
    )?;
    let app = app(&store)?;
    let cookie = login(&app).await?;
    let cookie = Some(cookie.as_str());

    let mut preserve = full_harness_put("/tmp/fake-acp-agent", true, json!({}));
    preserve["model"] = json!("legacy-model");
    preserve["args"] = json!(["--stdio"]);
    let preserved = call(
        &app,
        "PUT",
        "/api/router/harnesses/legacy",
        cookie,
        Some(preserve),
    )
    .await?;
    assert_eq!(preserved.status, StatusCode::OK);
    assert_eq!(preserved.body["command"], "/tmp/fake-acp-agent");
    assert_eq!(preserved.body["model"], "legacy-model");

    let mut replace = full_harness_put("/bin/sh", true, json!({}));
    replace["model"] = json!("legacy-model");
    let rejected = call(
        &app,
        "PUT",
        "/api/router/harnesses/legacy",
        cookie,
        Some(replace),
    )
    .await?;
    assert_eq!(rejected.status, StatusCode::BAD_REQUEST);

    let created = call(
        &app,
        "POST",
        "/api/router/harnesses",
        cookie,
        Some(json!({
            "name": "modeled",
            "command": "agy",
            "model": "  gemini-test  "
        })),
    )
    .await?;
    assert_eq!(created.status, StatusCode::CREATED);
    assert_eq!(created.body["model"], "gemini-test");

    let mut cleared = full_harness_put("agy", true, json!({}));
    cleared["model"] = Value::Null;
    let cleared = call(
        &app,
        "PUT",
        "/api/router/harnesses/modeled",
        cookie,
        Some(cleared),
    )
    .await?;
    assert_eq!(cleared.status, StatusCode::OK);
    assert_eq!(cleared.body["model"], Value::Null);
    Ok(())
}

enum StubLoadResult {
    Loaded(scomp_acp_bridge::LoadedSession),
    Unsupported,
    Busy,
    TimedOut,
    LoadTimedOut,
    Protocol,
    Spawn,
    ReplayTooLarge,
}

struct StubHarness {
    load_result: fn(String) -> StubLoadResult,
}

impl scomp_acp_bridge::Harness for StubHarness {
    fn ask<'a>(
        &'a self,
        _turn: scomp_acp_bridge::Turn,
        _progress: tokio::sync::mpsc::UnboundedSender<scomp_acp_bridge::Progress>,
    ) -> scomp_acp_bridge::BoxFuture<
        'a,
        Result<scomp_acp_bridge::TurnOutcome, scomp_acp_bridge::HarnessError>,
    > {
        Box::pin(async { Err(scomp_acp_bridge::HarnessError::LoadUnsupported) })
    }

    fn load_session<'a>(
        &'a self,
        session_id: String,
    ) -> scomp_acp_bridge::BoxFuture<
        'a,
        Result<scomp_acp_bridge::LoadedSession, scomp_acp_bridge::HarnessError>,
    > {
        let result = (self.load_result)(session_id);
        Box::pin(async move {
            match result {
                StubLoadResult::Loaded(loaded) => Ok(loaded),
                StubLoadResult::Unsupported => Err(scomp_acp_bridge::HarnessError::LoadUnsupported),
                StubLoadResult::Busy => Err(scomp_acp_bridge::HarnessError::Busy),
                StubLoadResult::TimedOut => Err(scomp_acp_bridge::HarnessError::TimedOut {
                    secs: 12,
                    cause: scomp_acp_bridge::TimeoutCause::Idle,
                }),
                StubLoadResult::LoadTimedOut => Err(scomp_acp_bridge::HarnessError::LoadTimedOut {
                    secs: 12,
                    cause: scomp_acp_bridge::TimeoutCause::Cap,
                }),
                StubLoadResult::Protocol => Err(scomp_acp_bridge::HarnessError::Protocol(
                    "secret protocol detail".to_owned(),
                )),
                StubLoadResult::Spawn => Err(scomp_acp_bridge::HarnessError::Spawn {
                    command: "fake".to_owned(),
                    reason: "secret spawn detail".to_owned(),
                }),
                StubLoadResult::ReplayTooLarge => {
                    Err(scomp_acp_bridge::HarnessError::ReplayTooLarge)
                }
            }
        })
    }

    fn shutdown(&self) -> scomp_acp_bridge::BoxFuture<'_, ()> {
        Box::pin(async {})
    }

    fn status(&self) -> scomp_acp_bridge::HarnessStatus {
        scomp_acp_bridge::HarnessStatus {
            spawned: true,
            active_turns: 2,
        }
    }
}

fn app_with_harness(
    store: &Store,
    harness_name: &str,
    load_result: fn(String) -> StubLoadResult,
) -> Result<Router, Box<dyn std::error::Error>> {
    app_with_harness_and_optional_counter(store, harness_name, load_result, None)
}

fn app_with_harness_and_counter(
    store: &Store,
    harness_name: &str,
    load_result: fn(String) -> StubLoadResult,
    counter: Arc<AtomicU64>,
) -> Result<Router, Box<dyn std::error::Error>> {
    app_with_harness_and_optional_counter(store, harness_name, load_result, Some(counter))
}

/// Canonical construction path for test apps with a stub harness; the
/// active-task counter handle is attached only when `counter` is `Some`.
fn app_with_harness_and_optional_counter(
    store: &Store,
    harness_name: &str,
    load_result: fn(String) -> StubLoadResult,
    counter: Option<Arc<AtomicU64>>,
) -> Result<Router, Box<dyn std::error::Error>> {
    let state = AdminState::new(
        store.clone(),
        Some(hash_password(PASSWORD)?),
        std::env::temp_dir(),
    )?
    .with_harness(
        Arc::from(harness_name),
        Arc::new(StubHarness { load_result }),
    );
    let state = match counter {
        Some(counter) => state.with_active_task_counter(counter),
        None => state,
    };
    Ok(router(state))
}

#[tokio::test]
async fn conversation_history_requires_auth_and_handles_missing_and_unconfigured_harness()
-> Result<(), Box<dyn std::error::Error>> {
    let store = Store::open_in_memory()?;
    store.conversation_insert("c1", "omp", "s1")?;
    let app = app(&store)?;

    let unauth = call(&app, "GET", "/api/conversations/c1/history", None, None).await?;
    assert_eq!(unauth.status, StatusCode::UNAUTHORIZED);
    assert_eq!(unauth.cache_control.as_deref(), Some("no-store"));

    let cookie = login(&app).await?;
    let missing = call(
        &app,
        "GET",
        "/api/conversations/unknown/history",
        Some(&cookie),
        None,
    )
    .await?;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(missing.body["error"], "conversation not found");

    let unavailable = call(
        &app,
        "GET",
        "/api/conversations/c1/history",
        Some(&cookie),
        None,
    )
    .await?;
    assert_eq!(unavailable.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        unavailable.body["error"],
        "harness session loading is unavailable"
    );

    Ok(())
}

#[tokio::test]
async fn conversation_history_maps_harness_errors_and_replays_items()
-> Result<(), Box<dyn std::error::Error>> {
    let store = Store::open_in_memory()?;
    store.conversation_insert("c1", "omp", "sess-1")?;

    // Harness name mismatch -> 409 Conflict
    let mismatch_app = app_with_harness(&store, "agy", |sid| {
        StubLoadResult::Loaded(scomp_acp_bridge::LoadedSession {
            session_id: sid,
            items: Vec::new(),
        })
    })?;
    let cookie = login(&mismatch_app).await?;
    let mismatch = call(
        &mismatch_app,
        "GET",
        "/api/conversations/c1/history",
        Some(&cookie),
        None,
    )
    .await?;
    assert_eq!(mismatch.status, StatusCode::CONFLICT);
    assert_eq!(mismatch.cache_control.as_deref(), Some("no-store"));
    assert_eq!(
        mismatch.body["error"],
        "conversation c1 belongs to harness omp, but the active harness is agy"
    );

    // LoadUnsupported -> 501 Not Implemented
    let unsupported_app = app_with_harness(&store, "omp", |_| StubLoadResult::Unsupported)?;
    let cookie = login(&unsupported_app).await?;
    let unsupported = call(
        &unsupported_app,
        "GET",
        "/api/conversations/c1/history",
        Some(&cookie),
        None,
    )
    .await?;
    assert_eq!(unsupported.status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(unsupported.cache_control.as_deref(), Some("no-store"));
    assert_eq!(
        unsupported.body["error"],
        "the harness does not support session/load"
    );

    // Busy -> 409 Conflict
    let busy_app = app_with_harness(&store, "omp", |_| StubLoadResult::Busy)?;
    let cookie = login(&busy_app).await?;
    let busy = call(
        &busy_app,
        "GET",
        "/api/conversations/c1/history",
        Some(&cookie),
        None,
    )
    .await?;
    assert_eq!(busy.status, StatusCode::CONFLICT);
    assert_eq!(busy.cache_control.as_deref(), Some("no-store"));
    assert_eq!(
        busy.body["error"],
        "a turn is already running in this conversation"
    );

    let timeout_app = app_with_harness(&store, "omp", |_| StubLoadResult::TimedOut)?;
    let cookie = login(&timeout_app).await?;
    let timeout = call(
        &timeout_app,
        "GET",
        "/api/conversations/c1/history",
        Some(&cookie),
        None,
    )
    .await?;
    assert_eq!(timeout.status, StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(timeout.cache_control.as_deref(), Some("no-store"));
    assert_eq!(
        timeout.body["error"],
        scomp_acp_bridge::HarnessError::TimedOut {
            secs: 12,
            cause: scomp_acp_bridge::TimeoutCause::Idle,
        }
        .to_string()
    );

    let load_timeout_app = app_with_harness(&store, "omp", |_| StubLoadResult::LoadTimedOut)?;
    let cookie = login(&load_timeout_app).await?;
    let load_timeout = call(
        &load_timeout_app,
        "GET",
        "/api/conversations/c1/history",
        Some(&cookie),
        None,
    )
    .await?;
    assert_eq!(load_timeout.status, StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(load_timeout.cache_control.as_deref(), Some("no-store"));
    assert_eq!(
        load_timeout.body["error"],
        scomp_acp_bridge::HarnessError::LoadTimedOut {
            secs: 12,
            cause: scomp_acp_bridge::TimeoutCause::Cap,
        }
        .to_string()
    );

    for result in [StubLoadResult::Protocol, StubLoadResult::Spawn] {
        let error_app = match result {
            StubLoadResult::Protocol => {
                app_with_harness(&store, "omp", |_| StubLoadResult::Protocol)?
            }
            StubLoadResult::Spawn => app_with_harness(&store, "omp", |_| StubLoadResult::Spawn)?,
            _ => return Err("unexpected stub result".into()),
        };
        let cookie = login(&error_app).await?;
        let error = call(
            &error_app,
            "GET",
            "/api/conversations/c1/history",
            Some(&cookie),
            None,
        )
        .await?;
        assert_eq!(error.status, StatusCode::BAD_GATEWAY);
        assert_eq!(error.cache_control.as_deref(), Some("no-store"));
        assert_eq!(error.body["error"], "harness session loading failed");
        assert!(
            !error.body["error"]
                .as_str()
                .unwrap_or_default()
                .contains("secret")
        );
    }

    let replay_app = app_with_harness(&store, "omp", |_| StubLoadResult::ReplayTooLarge)?;
    let cookie = login(&replay_app).await?;
    let replay = call(
        &replay_app,
        "GET",
        "/api/conversations/c1/history",
        Some(&cookie),
        None,
    )
    .await?;
    assert_eq!(replay.status, StatusCode::BAD_GATEWAY);
    assert_eq!(replay.cache_control.as_deref(), Some("no-store"));
    assert_eq!(
        replay.body["error"],
        scomp_acp_bridge::HarnessError::ReplayTooLarge.to_string()
    );

    // Success -> 200 OK with Cache-Control: no-store and exact payload
    let ok_app = app_with_harness(&store, "omp", |session_id| {
        StubLoadResult::Loaded(scomp_acp_bridge::LoadedSession {
            session_id,
            items: vec![
                scomp_acp_bridge::ReplayedItem::Message {
                    role: scomp_acp_bridge::MessageRole::User,
                    text: "hello".to_owned(),
                },
                scomp_acp_bridge::ReplayedItem::Message {
                    role: scomp_acp_bridge::MessageRole::Assistant,
                    text: "hi there".to_owned(),
                },
            ],
        })
    })?;
    let cookie = login(&ok_app).await?;
    let ok = call(
        &ok_app,
        "GET",
        "/api/conversations/c1/history",
        Some(&cookie),
        None,
    )
    .await?;
    assert_eq!(ok.status, StatusCode::OK);
    assert_eq!(ok.cache_control.as_deref(), Some("no-store"));
    assert_eq!(
        ok.body,
        json!({
            "conversation_id": "c1",
            "harness": "omp",
            "session_id": "sess-1",
            "items": [
                { "kind": "message", "role": "user", "text": "hello" },
                { "kind": "message", "role": "assistant", "text": "hi there" }
            ]
        })
    );

    Ok(())
}

#[tokio::test]
async fn task_types_require_session_and_set_no_store() -> Result<(), Box<dyn std::error::Error>> {
    let app = app(&Store::open_in_memory()?)?;

    for (method, uri, body) in [
        ("GET", "/api/task-types", None),
        (
            "POST",
            "/api/task-types",
            Some(json!({
                "name": "review",
                "acp_command": "/review",
                "description": "Run a review."
            })),
        ),
        ("GET", "/api/task-types/ask", None),
        (
            "PUT",
            "/api/task-types/ask",
            Some(json!({
                "acp_command": null,
                "description": "Updated ask.",
                "enabled": true
            })),
        ),
        ("POST", "/api/task-types/ask/enable", None),
        ("POST", "/api/task-types/ask/disable", None),
        ("DELETE", "/api/task-types/ask", None),
    ] {
        let reply = call(&app, method, uri, None, body).await?;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{method} {uri}");
        assert_eq!(reply.cache_control.as_deref(), Some("no-store"));
        assert_eq!(reply.body["error"], "not authenticated");
    }

    Ok(())
}

#[tokio::test]
async fn task_types_crud_and_validation_lifecycle() -> Result<(), Box<dyn std::error::Error>> {
    let app = app(&Store::open_in_memory()?)?;
    let cookie = login(&app).await?;
    let cookie = Some(cookie.as_str());

    let initial = call(&app, "GET", "/api/task-types", cookie, None).await?;
    assert_eq!(initial.status, StatusCode::OK);
    assert_eq!(initial.cache_control.as_deref(), Some("no-store"));
    let initial_names: Vec<&str> = initial
        .body
        .as_array()
        .ok_or("expected array")?
        .iter()
        .filter_map(|item| item["name"].as_str())
        .collect();
    assert_eq!(initial_names, vec!["ask", "clarify", "ship"]);

    // Unknown JSON fields rejected with 422.
    let unknown_create = call(
        &app,
        "POST",
        "/api/task-types",
        cookie,
        Some(json!({
            "name": "review",
            "description": "Run a review.",
            "extra": true
        })),
    )
    .await?;
    assert_eq!(unknown_create.status, StatusCode::UNPROCESSABLE_ENTITY);

    let unknown_update = call(
        &app,
        "PUT",
        "/api/task-types/ask",
        cookie,
        Some(json!({
            "description": "Ask.",
            "enabled": true,
            "extra": true
        })),
    )
    .await?;
    assert_eq!(unknown_update.status, StatusCode::UNPROCESSABLE_ENTITY);

    // Invalid inputs rejected with 400.
    for payload in [
        json!({ "name": "Review", "description": "Uppercase name." }),
        json!({ "name": "bad name", "description": "Spaces in name." }),
        json!({ "name": "-review", "description": "Leading hyphen." }),
        json!({ "name": "bad-cmd", "acp_command": "review", "description": "Missing slash." }),
        json!({ "name": "bare-slash", "acp_command": "/", "description": "Bare slash." }),
        json!({ "name": "newline-cmd", "acp_command": "/rev\niew", "description": "Newline." }),
        json!({ "name": "empty-desc", "description": "   " }),
        json!({ "name": "zero-ttl", "description": "Zero TTL.", "ttl_secs": 0 }),
    ] {
        let bad = call(&app, "POST", "/api/task-types", cookie, Some(payload)).await?;
        assert_eq!(bad.status, StatusCode::BAD_REQUEST);
        assert_eq!(bad.cache_control.as_deref(), Some("no-store"));
    }

    // Create `review` with `/review`.
    let created = call(
        &app,
        "POST",
        "/api/task-types",
        cookie,
        Some(json!({
            "name": "review",
            "acp_command": "/review",
            "description": "Review a diff or pull request.",
            "ttl_secs": 120
        })),
    )
    .await?;
    assert_eq!(created.status, StatusCode::CREATED);
    assert_eq!(created.cache_control.as_deref(), Some("no-store"));
    assert_eq!(created.body["name"], "review");
    assert_eq!(created.body["acp_command"], "/review");
    assert_eq!(
        created.body["description"],
        "Review a diff or pull request."
    );
    assert_eq!(created.body["ttl_secs"], 120);
    assert_eq!(created.body["enabled"], true);

    // Invalid PUT inputs rejected with 400 + no-store.
    for payload in [
        json!({ "acp_command": "review", "description": "Missing slash.", "enabled": true }),
        json!({ "acp_command": "/", "description": "Bare slash.", "enabled": true }),
        json!({ "acp_command": "/rev\niew", "description": "Newline.", "enabled": true }),
        json!({ "acp_command": null, "description": "   ", "enabled": true }),
        json!({ "acp_command": null, "description": "Zero TTL.", "ttl_secs": 0, "enabled": true }),
    ] {
        let bad = call(&app, "PUT", "/api/task-types/review", cookie, Some(payload)).await?;
        assert_eq!(bad.status, StatusCode::BAD_REQUEST);
        assert_eq!(bad.cache_control.as_deref(), Some("no-store"));
    }

    // Create disabled task type explicitly.
    let created_disabled = call(
        &app,
        "POST",
        "/api/task-types",
        cookie,
        Some(json!({
            "name": "draft",
            "description": "Initially disabled task type.",
            "enabled": false
        })),
    )
    .await?;
    assert_eq!(created_disabled.status, StatusCode::CREATED);
    assert_eq!(created_disabled.cache_control.as_deref(), Some("no-store"));
    assert_eq!(created_disabled.body["enabled"], false);

    // Duplicate create returns 409.
    let duplicate = call(
        &app,
        "POST",
        "/api/task-types",
        cookie,
        Some(json!({
            "name": "review",
            "description": "Duplicate."
        })),
    )
    .await?;
    assert_eq!(duplicate.status, StatusCode::CONFLICT);
    assert_eq!(duplicate.cache_control.as_deref(), Some("no-store"));

    // Get created record.
    let fetched = call(&app, "GET", "/api/task-types/review", cookie, None).await?;
    assert_eq!(fetched.status, StatusCode::OK);
    assert_eq!(fetched.cache_control.as_deref(), Some("no-store"));
    assert_eq!(fetched.body["acp_command"], "/review");

    // Update record.
    let updated = call(
        &app,
        "PUT",
        "/api/task-types/review",
        cookie,
        Some(json!({
            "acp_command": "/code-review",
            "description": "Updated review task.",
            "ttl_secs": 60,
            "enabled": true
        })),
    )
    .await?;
    assert_eq!(updated.status, StatusCode::OK);
    assert_eq!(updated.cache_control.as_deref(), Some("no-store"));
    assert_eq!(updated.body["acp_command"], "/code-review");
    assert_eq!(updated.body["description"], "Updated review task.");
    assert_eq!(updated.body["ttl_secs"], 60);
    assert_eq!(updated.body["enabled"], true);

    // Disable record.
    let disabled = call(&app, "POST", "/api/task-types/review/disable", cookie, None).await?;
    assert_eq!(disabled.status, StatusCode::OK);
    assert_eq!(disabled.cache_control.as_deref(), Some("no-store"));
    assert_eq!(disabled.body["enabled"], false);

    // Re-enable record.
    let enabled = call(&app, "POST", "/api/task-types/review/enable", cookie, None).await?;
    assert_eq!(enabled.status, StatusCode::OK);
    assert_eq!(enabled.cache_control.as_deref(), Some("no-store"));
    assert_eq!(enabled.body["enabled"], true);

    // Delete record.
    let deleted = call(&app, "DELETE", "/api/task-types/review", cookie, None).await?;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    assert_eq!(deleted.cache_control.as_deref(), Some("no-store"));

    // Unknown name on GET/PUT/enable/disable/DELETE returns 404.
    let missing_get = call(&app, "GET", "/api/task-types/review", cookie, None).await?;
    assert_eq!(missing_get.status, StatusCode::NOT_FOUND);

    let missing_put = call(
        &app,
        "PUT",
        "/api/task-types/review",
        cookie,
        Some(json!({
            "acp_command": null,
            "description": "Valid.",
            "enabled": true
        })),
    )
    .await?;
    assert_eq!(missing_put.status, StatusCode::NOT_FOUND);

    for (method, uri) in [
        ("POST", "/api/task-types/review/enable"),
        ("POST", "/api/task-types/review/disable"),
        ("DELETE", "/api/task-types/review"),
    ] {
        let res = call(&app, method, uri, cookie, None).await?;
        assert_eq!(res.status, StatusCode::NOT_FOUND, "{method} {uri}");
        assert_eq!(res.cache_control.as_deref(), Some("no-store"));
    }

    Ok(())
}

#[tokio::test]
async fn runtime_status_requires_auth() -> Result<(), Box<dyn std::error::Error>> {
    let store = Store::open_in_memory()?;
    let app = app_with_harness_and_counter(
        &store,
        "omp",
        |_| StubLoadResult::Unsupported,
        Arc::new(AtomicU64::new(0)),
    )?;

    let reply = call(&app, "GET", "/api/runtime/status", None, None).await?;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(reply.cache_control.as_deref(), Some("no-store"));

    Ok(())
}

#[tokio::test]
async fn runtime_status_unavailable_without_harness_or_counter()
-> Result<(), Box<dyn std::error::Error>> {
    let store = Store::open_in_memory()?;
    let app = app(&store)?;
    let cookie = login(&app).await?;

    let reply = call(&app, "GET", "/api/runtime/status", Some(&cookie), None).await?;
    assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(reply.cache_control.as_deref(), Some("no-store"));
    assert_eq!(reply.body, json!({ "error": "runtime status unavailable" }));

    Ok(())
}

#[tokio::test]
async fn runtime_status_unavailable_without_counter() -> Result<(), Box<dyn std::error::Error>> {
    let store = Store::open_in_memory()?;
    let app = app_with_harness(&store, "omp", |_| StubLoadResult::Unsupported)?;
    let cookie = login(&app).await?;

    let reply = call(&app, "GET", "/api/runtime/status", Some(&cookie), None).await?;
    assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(reply.cache_control.as_deref(), Some("no-store"));
    assert_eq!(reply.body, json!({ "error": "runtime status unavailable" }));

    Ok(())
}

#[tokio::test]
async fn runtime_status_reports_harness_and_active_tasks() -> Result<(), Box<dyn std::error::Error>>
{
    let store = Store::open_in_memory()?;
    let counter = Arc::new(AtomicU64::new(0));
    counter.store(3, Ordering::Relaxed);
    let app =
        app_with_harness_and_counter(&store, "omp", |_| StubLoadResult::Unsupported, counter)?;
    let cookie = login(&app).await?;

    let reply = call(&app, "GET", "/api/runtime/status", Some(&cookie), None).await?;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.cache_control.as_deref(), Some("no-store"));
    assert_eq!(
        reply.body,
        json!({
            "active_harness": {
                "name": "omp",
                "spawned": true,
                "active_turns": 2,
            },
            "active_tasks": 3,
        })
    );
    // Exact-shape equality above already guarantees the absence of env values,
    // command/args, and error details; assert the sensitive keys explicitly.
    assert!(reply.body.get("env").is_none());
    assert!(reply.body.get("command").is_none());
    assert!(reply.body["active_harness"].get("env").is_none());
    assert!(reply.body["active_harness"].get("command").is_none());
    assert!(reply.body["active_harness"].get("args").is_none());

    Ok(())
}
