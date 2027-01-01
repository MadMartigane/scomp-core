//! Token endpoint: authorization-code exchange and refresh-token rotation
//! (RFC 6749 + OAuth 2.1 rotation with family reuse detection).

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use scomp_storage::{OAuthCodeExchange, OAuthTokenPair, OAuthTokenTtl, StoreError, hash_secret};

use super::OAuthState;
use super::util::{oauth_error_response, parse_form};

use crate::util::now_secs;

/// Token route (public; public clients are PKCE-bound, no client auth).
pub fn router() -> Router<OAuthState> {
    Router::new().route("/oauth/token", post(token))
}

/// Token endpoint responses always carry `Cache-Control: no-store`.
fn json_response(status: StatusCode, value: serde_json::Value) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    (status, headers, Json(value)).into_response()
}

fn token_ttl(state: &OAuthState) -> OAuthTokenTtl {
    OAuthTokenTtl {
        access_secs: state.access_token_ttl_secs as i64,
        refresh_secs: state.refresh_token_ttl_secs as i64,
    }
}

fn pair_response(pair: &OAuthTokenPair, state: &OAuthState) -> Response {
    json_response(
        StatusCode::OK,
        serde_json::json!({
            "access_token": pair.access_token.clone(),
            "token_type": "Bearer",
            "expires_in": state.access_token_ttl_secs,
            "refresh_token": pair.refresh_token.clone(),
            "scope": pair.scope.clone(),
        }),
    )
}

async fn token(State(state): State<OAuthState>, body: Bytes) -> Response {
    let Ok(params) = parse_form(&body) else {
        return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let get = |key: &str| params.get(key).cloned();
    let now = now_secs();
    match get("grant_type").as_deref() {
        Some("authorization_code") => {
            let (Some(client_id), Some(code), Some(redirect_uri), Some(code_verifier)) = (
                get("client_id"),
                get("code"),
                get("redirect_uri"),
                get("code_verifier"),
            ) else {
                return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_request");
            };
            let Some(resource) = state.resolve_resource(get("resource").as_deref()) else {
                return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_target");
            };
            // Atomic code exchange: binding + PKCE checks inside one
            // Immediate transaction before consume + pair insert.
            let code_hash = hash_secret(&code);
            match state.store.oauth_code_exchange(&OAuthCodeExchange {
                code_hash: &code_hash,
                client_id: &client_id,
                redirect_uri: &redirect_uri,
                resource: &resource,
                code_verifier: &code_verifier,
                ttl: token_ttl(&state),
                now,
            }) {
                Ok(Some(pair)) => pair_response(&pair, &state),
                Ok(None) => oauth_error_response(StatusCode::BAD_REQUEST, "invalid_grant"),
                Err(error) => {
                    tracing::error!(%error, "OAuth code exchange failed");
                    oauth_error_response(StatusCode::INTERNAL_SERVER_ERROR, "server_error")
                }
            }
        }
        Some("refresh_token") => {
            let (Some(client_id), Some(refresh_token)) = (get("client_id"), get("refresh_token"))
            else {
                return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_request");
            };
            // Resolve the optional indicator against current configuration;
            // storage compares it with the family resource before mutation.
            let Some(resource) = state.resolve_resource(get("resource").as_deref()) else {
                return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_target");
            };
            // Rotation checks client and resource inside the transaction
            // before mutation; reuse detection is unchanged for a match.
            match state.store.oauth_refresh_token_rotate(
                &hash_secret(&refresh_token),
                &client_id,
                &resource,
                now,
                token_ttl(&state),
            ) {
                Ok(Some(pair)) => pair_response(&pair, &state),
                Ok(None) => oauth_error_response(StatusCode::BAD_REQUEST, "invalid_grant"),
                Err(StoreError::InvalidTarget(_)) => {
                    oauth_error_response(StatusCode::BAD_REQUEST, "invalid_target")
                }
                Err(error) => {
                    tracing::error!(%error, "OAuth refresh token rotation failed");
                    oauth_error_response(StatusCode::INTERNAL_SERVER_ERROR, "server_error")
                }
            }
        }
        _ => oauth_error_response(StatusCode::BAD_REQUEST, "unsupported_grant_type"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::now_secs;
    use axum::body::Body;
    use axum::http::Request;
    use scomp_storage::{OAuthCodeInput, random_hex};
    use tower::ServiceExt;

    use crate::oauth::test_state;

    /// RFC 7636 Appendix B verifier (43 unreserved chars).
    const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    const RESOURCE: &str = "http://127.0.0.1:8787/mcp";

    async fn post_token(state: OAuthState, body: &str) -> (StatusCode, serde_json::Value) {
        let app = router().with_state(state);
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/oauth/token")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(body.to_owned()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let cache = response.headers()[header::CACHE_CONTROL]
            .to_str()
            .unwrap()
            .to_owned();
        assert_eq!(cache, "no-store");
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// Persists an authorization code bound to the test client/resource.
    fn issue_code(state: &OAuthState) -> String {
        let code = random_hex(32).unwrap();
        state
            .store
            .oauth_code_insert(&OAuthCodeInput {
                code: code.clone(),
                client_id: "client-1".to_owned(),
                redirect_uri: "https://a.test/cb".to_owned(),
                resource: RESOURCE.to_owned(),
                scope: "mcp".to_owned(),
                code_challenge: scomp_storage::s256_challenge(VERIFIER),
                code_challenge_method: "S256".to_owned(),
                expires_at: now_secs() + 600,
            })
            .unwrap();
        code
    }

    fn exchange_body(code: &str, verifier: &str, resource: &str) -> String {
        format!(
            "grant_type=authorization_code&client_id=client-1&code={code}&redirect_uri=https%3A%2F%2Fa.test%2Fcb&code_verifier={verifier}&resource={}",
            form_urlencoded::byte_serialize(resource.as_bytes()).collect::<String>()
        )
    }

    #[tokio::test]
    async fn code_exchange_returns_both_tokens() {
        let state = test_state();
        let code = issue_code(&state);
        let (status, body) = post_token(state, &exchange_body(&code, VERIFIER, RESOURCE)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["access_token"].is_string());
        assert!(body["refresh_token"].is_string());
        assert_eq!(body["token_type"], "Bearer");
        assert_eq!(body["expires_in"], 3600);
        assert_eq!(body["scope"], "mcp");
    }

    #[tokio::test]
    async fn code_replay_is_rejected() {
        let state = test_state();
        let code = issue_code(&state);
        let body = exchange_body(&code, VERIFIER, RESOURCE);
        let (status, _) = post_token(state.clone(), &body).await;
        assert_eq!(status, StatusCode::OK);
        let (status, body) = post_token(state, &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_grant");
    }

    #[tokio::test]
    async fn wrong_verifier_is_rejected() {
        let state = test_state();
        let code = issue_code(&state);
        let other = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        // Wrong verifier → 400 invalid_grant, and the code is NOT burned.
        let (status, body) =
            post_token(state.clone(), &exchange_body(&code, other, RESOURCE)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_grant");
        // Retrying the SAME code with the correct verifier succeeds.
        let (status, body) = post_token(state, &exchange_body(&code, VERIFIER, RESOURCE)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["access_token"].is_string());
    }

    #[tokio::test]
    async fn wrong_resource_is_rejected() {
        let state = test_state();
        let code = issue_code(&state);
        // Wrong resource → 400 invalid_target; the code is NOT burned
        // (rejected before the storage exchange).
        let (status, body) = post_token(
            state.clone(),
            &exchange_body(&code, VERIFIER, "http://other.test/mcp"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_target");
        // Correct retry with the same code succeeds.
        let (status, _) = post_token(state, &exchange_body(&code, VERIFIER, RESOURCE)).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn unsupported_grant_is_rejected() {
        let (status, body) = post_token(test_state(), "grant_type=client_credentials").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "unsupported_grant_type");
    }

    async fn exchange(state: &OAuthState) -> String {
        let code = issue_code(state);
        let (status, body) =
            post_token(state.clone(), &exchange_body(&code, VERIFIER, RESOURCE)).await;
        assert_eq!(status, StatusCode::OK);
        body["refresh_token"].as_str().unwrap().to_owned()
    }

    fn refresh_body(refresh_token: &str) -> String {
        format!(
            "grant_type=refresh_token&client_id=client-1&refresh_token={refresh_token}&resource={}",
            form_urlencoded::byte_serialize(RESOURCE.as_bytes()).collect::<String>()
        )
    }

    #[tokio::test]
    async fn refresh_rotation_returns_new_pair_and_rejects_old() {
        let state = test_state();
        let old_refresh = exchange(&state).await;
        let (status, body) = post_token(state.clone(), &refresh_body(&old_refresh)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["access_token"].is_string());
        let new_refresh = body["refresh_token"].as_str().unwrap().to_owned();
        assert_ne!(new_refresh, old_refresh);
        // The rotated old refresh token is rejected.
        let (status, body) = post_token(state, &refresh_body(&old_refresh)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_grant");
    }

    #[tokio::test]
    async fn refresh_without_resource_rejects_changed_configuration() {
        let mut state = test_state();
        let old_refresh = exchange(&state).await;
        state.resource = "http://other.test/mcp".to_owned();
        let body =
            format!("grant_type=refresh_token&client_id=client-1&refresh_token={old_refresh}");
        let (status, body_json) = post_token(state.clone(), &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body_json["error"], "invalid_target");

        // The failed attempt did not rotate the family; restoring the resource
        // allows the same refresh token to rotate successfully.
        state.resource = RESOURCE.to_owned();
        let (status, body) = post_token(state, &refresh_body(&old_refresh)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["access_token"].is_string());
        assert!(body["refresh_token"].is_string());
    }

    #[tokio::test]
    async fn refresh_replay_revokes_the_whole_family() {
        let state = test_state();
        let old_refresh = exchange(&state).await;
        // Rotate once to get a descendant refresh token.
        let (status, body) = post_token(state.clone(), &refresh_body(&old_refresh)).await;
        assert_eq!(status, StatusCode::OK);
        let new_refresh = body["refresh_token"].as_str().unwrap().to_owned();
        // Replaying the rotated token revokes the entire family...
        let (status, _) = post_token(state.clone(), &refresh_body(&old_refresh)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // ...so the descendant refresh token is rejected too.
        let (status, body) = post_token(state, &refresh_body(&new_refresh)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_grant");
    }

    #[tokio::test]
    async fn token_resource_optional_defaults_to_configured() {
        let state = test_state();
        // resource omitted → defaults to the configured resource
        let code = issue_code(&state);
        let body = format!(
            "grant_type=authorization_code&client_id=client-1&code={code}&redirect_uri=https%3A%2F%2Fa.test%2Fcb&code_verifier={VERIFIER}"
        );
        let (status, _) = post_token(state.clone(), &body).await;
        assert_eq!(status, StatusCode::OK);
        // provided but wrong resource → 400 invalid_target
        let code = issue_code(&state);
        let (status, body) = post_token(
            state,
            &exchange_body(&code, VERIFIER, "http://other.test/mcp"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_target");
    }

    #[tokio::test]
    async fn wrong_client_and_redirect_do_not_burn_code() {
        let state = test_state();
        let resource = form_urlencoded::byte_serialize(RESOURCE.as_bytes()).collect::<String>();
        // Wrong client_id → 400 invalid_grant, code intact.
        let code = issue_code(&state);
        let body = format!(
            "grant_type=authorization_code&client_id=client-2&code={code}&redirect_uri=https%3A%2F%2Fa.test%2Fcb&code_verifier={VERIFIER}&resource={resource}"
        );
        let (status, body_json) = post_token(state.clone(), &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body_json["error"], "invalid_grant");
        let (status, _) =
            post_token(state.clone(), &exchange_body(&code, VERIFIER, RESOURCE)).await;
        assert_eq!(status, StatusCode::OK);
        // Wrong redirect_uri → 400 invalid_grant, code intact.
        let code = issue_code(&state);
        let body = format!(
            "grant_type=authorization_code&client_id=client-1&code={code}&redirect_uri=https%3A%2F%2Fevil.test%2Fcb&code_verifier={VERIFIER}&resource={resource}"
        );
        let (status, body_json) = post_token(state.clone(), &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body_json["error"], "invalid_grant");
        let (status, _) = post_token(state, &exchange_body(&code, VERIFIER, RESOURCE)).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn refresh_wrong_client_does_not_destroy_session() {
        let state = test_state();
        let refresh_token = exchange(&state).await;
        // Wrong client_id → 400 invalid_grant, family/session untouched.
        let wrong = format!(
            "grant_type=refresh_token&client_id=client-2&refresh_token={refresh_token}&resource={}",
            form_urlencoded::byte_serialize(RESOURCE.as_bytes()).collect::<String>()
        );
        let (status, body) = post_token(state.clone(), &wrong).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_grant");
        // The SAME old refresh token with the correct client still rotates.
        let (status, body) = post_token(state, &refresh_body(&refresh_token)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["access_token"].is_string());
        assert!(body["refresh_token"].is_string());
    }

    #[tokio::test]
    async fn duplicate_form_param_is_invalid_request() {
        let (status, body) = post_token(
            test_state(),
            "grant_type=authorization_code&grant_type=refresh_token",
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_request");
    }

    #[tokio::test]
    async fn missing_required_params_are_invalid_request() {
        for payload in [
            "grant_type=authorization_code&client_id=client-1",
            "grant_type=refresh_token&client_id=client-1",
        ] {
            let (status, body) = post_token(test_state(), payload).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(body["error"], "invalid_request");
        }
    }

    #[tokio::test]
    async fn expired_code_and_refresh_token_are_invalid_grant() {
        let state = test_state();
        let code = random_hex(32).unwrap();
        state
            .store
            .oauth_code_insert(&OAuthCodeInput {
                code: code.clone(),
                client_id: "client-1".to_owned(),
                redirect_uri: "https://a.test/cb".to_owned(),
                resource: RESOURCE.to_owned(),
                scope: "mcp".to_owned(),
                code_challenge: scomp_storage::s256_challenge(VERIFIER),
                code_challenge_method: "S256".to_owned(),
                expires_at: now_secs() - 10,
            })
            .unwrap();
        let (status, body) =
            post_token(state.clone(), &exchange_body(&code, VERIFIER, RESOURCE)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_grant");

        let expired_pair = state
            .store
            .oauth_token_issue(
                "client-1",
                RESOURCE,
                "mcp",
                OAuthTokenTtl {
                    access_secs: 60,
                    refresh_secs: 60,
                },
                now_secs() - 120,
            )
            .unwrap();
        let (status, body) = post_token(state, &refresh_body(&expired_pair.refresh_token)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_grant");
    }

    #[tokio::test]
    async fn refresh_with_explicit_mismatched_resource_is_invalid_target() {
        let state = test_state();
        let refresh_token = exchange(&state).await;
        let body = format!(
            "grant_type=refresh_token&client_id=client-1&refresh_token={refresh_token}&resource=http%3A%2F%2Fother.test%2Fmcp"
        );
        let (status, body_json) = post_token(state, &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body_json["error"], "invalid_target");
    }
}
