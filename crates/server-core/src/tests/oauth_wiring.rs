use super::*;

#[tokio::test]
async fn history_route_accepts_oauth_token() {
    let store = Store::open_in_memory().unwrap();
    let harness: Arc<dyn Harness> = Arc::new(StubHarness::with_result(StubLoadResult::Ok(
        scomp_acp_bridge::LoadedSession {
            session_id: "sess-1".to_owned(),
            items: vec![],
        },
    )));
    let app = test_history_app_with_oauth(
        &store,
        "fake",
        harness,
        vec!["localhost".to_owned()],
        Vec::new(),
        &oauth_enabled_config(),
    );
    store
        .conversation_insert("conv-1", "fake", "sess-1")
        .unwrap();
    // Static Bearer still accepted on history routes.
    let (_, static_token) = store.token_create("history-static").unwrap();
    let response = send_history_get(&app, "conv-1", Some(&format!("Bearer {static_token}"))).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_no_store(&response);
    // OAuth access token bound to the resource is accepted.
    let pair = issue_oauth_pair(&store, OAUTH_RESOURCE, now_secs());
    let response = send_history_get(
        &app,
        "conv-1",
        Some(&format!("Bearer {}", pair.access_token)),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_no_store(&response);
    // Missing token → 401 with resource_metadata.
    let response = send_history_get(&app, "conv-1", None).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let header = response.headers()[axum::http::header::WWW_AUTHENTICATE]
        .to_str()
        .unwrap();
    assert_eq!(
        header,
        "Bearer resource_metadata=\"http://127.0.0.1:8787/.well-known/oauth-protected-resource\""
    );
    // Garbage token → 401 with error="invalid_token".
    let response = send_history_get(&app, "conv-1", Some("Bearer garbage")).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let header = response.headers()[axum::http::header::WWW_AUTHENTICATE]
        .to_str()
        .unwrap();
    assert_eq!(
        header,
        "Bearer resource_metadata=\"http://127.0.0.1:8787/.well-known/oauth-protected-resource\" error=\"invalid_token\""
    );
}

#[tokio::test]
async fn oauth_enabled_mcp_401_carries_resource_metadata() {
    let store = Store::open_in_memory().unwrap();
    let app = test_mcp_app(&store, &oauth_enabled_config());
    let response = request(
        &app,
        "POST",
        "/mcp",
        &[("host", "localhost")],
        Body::empty(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let header = response.headers()[axum::http::header::WWW_AUTHENTICATE]
        .to_str()
        .unwrap();
    assert_eq!(
        header,
        "Bearer resource_metadata=\"http://127.0.0.1:8787/.well-known/oauth-protected-resource\""
    );
}

#[tokio::test]
async fn oauth_enabled_accepts_static_and_oauth_tokens() {
    let store = Store::open_in_memory().unwrap();
    let (_, static_token) = store.token_create("static").unwrap();
    let pair = issue_oauth_pair(&store, OAUTH_RESOURCE, now_secs());
    let app = test_mcp_app(&store, &oauth_enabled_config());
    let auth = format!("Bearer {static_token}");
    let response = request(
        &app,
        "POST",
        "/mcp",
        &[("host", "localhost"), ("authorization", &auth)],
        Body::empty(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let auth = format!("Bearer {}", pair.access_token);
    let response = request(
        &app,
        "POST",
        "/mcp",
        &[("host", "localhost"), ("authorization", &auth)],
        Body::empty(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    // The OAuth access token is also accepted on history routes.
    let harness: Arc<dyn Harness> = Arc::new(StubHarness(StubLoadResult::ReplayTooLarge));
    let history_app = history_router(
        HistoryState::new(store.clone(), Arc::from("fake"), harness),
        HttpSecurity::new(vec!["localhost".to_owned()], Vec::new()),
    )
    .layer(middleware::from_fn_with_state(
        McpAuthState {
            store: store.clone(),
            oauth: Some(oauth::OAuthAuthInfo {
                issuer: OAUTH_ISSUER.to_owned(),
                resource: OAUTH_RESOURCE.to_owned(),
            }),
        },
        require_mcp_auth,
    ));
    let auth = format!("Bearer {}", pair.access_token);
    let response = send_history_get(&history_app, "conv-1", Some(&auth)).await;
    assert_ne!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn oauth_enabled_rejects_wrong_resource_and_garbage_tokens() {
    let store = Store::open_in_memory().unwrap();
    let pair = issue_oauth_pair(&store, "http://other.test/mcp", now_secs());
    let app = test_mcp_app(&store, &oauth_enabled_config());
    for token in [pair.access_token, "garbage".to_owned()] {
        let auth = format!("Bearer {token}");
        let response = request(
            &app,
            "POST",
            "/mcp",
            &[("host", "localhost"), ("authorization", &auth)],
            Body::empty(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let header = response.headers()[axum::http::header::WWW_AUTHENTICATE]
            .to_str()
            .unwrap();
        assert!(header.contains("error=\"invalid_token\""));
    }
}

#[tokio::test]
async fn oauth_endpoints_are_public_without_bearer() {
    let store = Store::open_in_memory().unwrap();
    store
        .oauth_client_insert(&scomp_storage::OAuthClientInput {
            client_id: "client-1".to_owned(),
            name: "Test client".to_owned(),
            redirect_uris: vec!["https://a.test/cb".to_owned()],
            token_endpoint_auth_method: "none".to_owned(),
        })
        .unwrap();
    let app = test_mcp_app(&store, &oauth_enabled_config());
    for uri in [
        "/.well-known/oauth-protected-resource",
        "/.well-known/oauth-protected-resource/mcp",
        "/.well-known/oauth-authorization-server",
    ] {
        let response = request(&app, "GET", uri, &[("host", "localhost")], Body::empty()).await;
        assert_eq!(response.status(), StatusCode::OK, "{uri}");
    }
    let response = request(
        &app,
        "POST",
        "/oauth/register",
        &[("host", "localhost"), ("content-type", "application/json")],
        Body::from(r#"{"client_name":"t","redirect_uris":["https://a.test/cb"]}"#),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let response = request(
        &app,
        "GET",
        "/oauth/authorize?response_type=code&client_id=client-1&redirect_uri=https%3A%2F%2Fa.test%2Fcb&code_challenge=abc&code_challenge_method=S256",
        &[("host", "localhost")],
        Body::empty(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = request(
        &app,
        "POST",
        "/oauth/token",
        &[("host", "localhost")],
        Body::empty(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn oauth_security_rejects_foreign_host_and_origin() {
    let store = Store::open_in_memory().unwrap();
    let app = test_mcp_app(&store, &oauth_enabled_config());
    let response = request(
        &app,
        "GET",
        "/.well-known/oauth-protected-resource",
        &[("host", "evil.test")],
        Body::empty(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = request(
        &app,
        "POST",
        "/oauth/register",
        &[
            ("host", "localhost"),
            ("content-type", "application/json"),
            ("origin", "http://evil.test"),
        ],
        Body::from(r#"{"client_name":"t","redirect_uris":["https://a.test/cb"]}"#),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    // Same-issuer Origin passes the augmented allowlist.
    let response = request(
        &app,
        "POST",
        "/oauth/register",
        &[
            ("host", "localhost"),
            ("content-type", "application/json"),
            ("origin", OAUTH_ISSUER),
        ],
        Body::from(r#"{"client_name":"t","redirect_uris":["https://a.test/cb"]}"#),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn oauth_disabled_mode_is_legacy() {
    let store = Store::open_in_memory().unwrap();
    let (_, static_token) = store.token_create("static").unwrap();
    let app = test_mcp_app(&store, &OAuthConfig::default());
    let response = request(
        &app,
        "POST",
        "/mcp",
        &[("host", "localhost")],
        Body::empty(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        response.headers()[axum::http::header::WWW_AUTHENTICATE]
            .to_str()
            .unwrap(),
        "Bearer"
    );
    let auth = format!("Bearer {static_token}");
    let response = request(
        &app,
        "POST",
        "/mcp",
        &[("host", "localhost"), ("authorization", &auth)],
        Body::empty(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    // OAuth routes are not merged while disabled: the request falls
    // through to the router fallback, which the auth layer (pre-existing
    // behavior, unchanged) answers with the legacy bare `Bearer` 401.
    let response = request(
        &app,
        "GET",
        "/.well-known/oauth-protected-resource",
        &[("host", "localhost")],
        Body::empty(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        response.headers()[axum::http::header::WWW_AUTHENTICATE]
            .to_str()
            .unwrap(),
        "Bearer"
    );
}

#[tokio::test]
async fn oauth_enabled_rejects_expired_token() {
    let store = Store::open_in_memory().unwrap();
    // Issued in the past with a 1 h TTL: already expired at verify time.
    let pair = issue_oauth_pair(&store, OAUTH_RESOURCE, now_secs() - 7200);
    let app = test_mcp_app(&store, &oauth_enabled_config());
    let auth = format!("Bearer {}", pair.access_token);
    let response = request(
        &app,
        "POST",
        "/mcp",
        &[("host", "localhost"), ("authorization", &auth)],
        Body::empty(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn oauth_enabled_rejects_revoked_token() {
    let store = Store::open_in_memory().unwrap();
    let pair = issue_oauth_pair(&store, OAUTH_RESOURCE, now_secs());
    store.oauth_family_revoke(&pair.family_id).unwrap();
    let app = test_mcp_app(&store, &oauth_enabled_config());
    let auth = format!("Bearer {}", pair.access_token);
    let response = request(
        &app,
        "POST",
        "/mcp",
        &[("host", "localhost"), ("authorization", &auth)],
        Body::empty(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}
