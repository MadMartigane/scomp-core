//! RFC 7591 Dynamic Client Registration: `POST /oauth/register`.
//! Public clients only (`token_endpoint_auth_method = "none"`), PKCE-bound.

use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use scomp_storage::{OAuthClientInput, random_hex};
use serde::Deserialize;
use serde_json::json;

use super::OAuthState;
use super::util::oauth_error_response;
use crate::config::{OAuthUrlKind, validate_oauth_url};

/// Random bytes for a generated DCR `client_id`.
const CLIENT_ID_RANDOM_BYTES: usize = 16;
const MAX_CLIENT_NAME_LEN: usize = 256;
const MAX_REDIRECT_URIS: usize = 16;
const MAX_REDIRECT_URI_LEN: usize = 2048;
const MAX_OAUTH_CLIENTS: usize = 1000;

#[derive(Deserialize)]
struct RegisterRequest {
    client_name: Option<String>,
    redirect_uris: Vec<String>,
    grant_types: Option<Vec<String>>,
    response_types: Option<Vec<String>>,
    token_endpoint_auth_method: Option<String>,
}

/// DCR routes (public, no Bearer token required).
pub fn router() -> Router<OAuthState> {
    Router::new().route("/oauth/register", post(register))
}

async fn register(State(state): State<OAuthState>, Json(body): Json<RegisterRequest>) -> Response {
    if !state.register_limiter.allow() {
        return oauth_error_response(StatusCode::TOO_MANY_REQUESTS, "temporarily_unavailable");
    }
    let client_name = body.client_name.unwrap_or_default();
    if client_name.len() > MAX_CLIENT_NAME_LEN {
        return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_client_metadata");
    }
    if body.redirect_uris.is_empty()
        || body.redirect_uris.len() > MAX_REDIRECT_URIS
        || body.redirect_uris.iter().any(|uri| {
            uri.len() > MAX_REDIRECT_URI_LEN
                || validate_oauth_url(
                    uri,
                    "oauth.clients.redirect_uris",
                    OAuthUrlKind::RedirectUri,
                )
                .is_err()
        })
    {
        return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_redirect_uri");
    }
    if let Some(grants) = &body.grant_types
        && (grants.is_empty()
            || grants
                .iter()
                .any(|grant| grant != "authorization_code" && grant != "refresh_token"))
    {
        return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_client_metadata");
    }
    if let Some(response_types) = &body.response_types
        && (response_types.is_empty() || response_types.iter().any(|rt| rt != "code"))
    {
        return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_client_metadata");
    }
    if let Some(method) = &body.token_endpoint_auth_method
        && method != "none"
    {
        return oauth_error_response(StatusCode::BAD_REQUEST, "invalid_client_metadata");
    }
    match state.store.oauth_client_count() {
        Ok(count) if count >= MAX_OAUTH_CLIENTS => {
            return oauth_error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "temporarily_unavailable",
            );
        }
        Ok(_) => {}
        Err(_) => return oauth_error_response(StatusCode::INTERNAL_SERVER_ERROR, "server_error"),
    }
    let client_id = match random_hex(CLIENT_ID_RANDOM_BYTES) {
        Ok(id) => id,
        Err(_) => return oauth_error_response(StatusCode::INTERNAL_SERVER_ERROR, "server_error"),
    };
    let client = match state.store.oauth_client_insert(&OAuthClientInput {
        client_id,
        name: client_name,
        redirect_uris: body.redirect_uris,
        token_endpoint_auth_method: "none".to_owned(),
    }) {
        Ok(client) => client,
        Err(_) => return oauth_error_response(StatusCode::INTERNAL_SERVER_ERROR, "server_error"),
    };
    (
        StatusCode::CREATED,
        Json(json!({
            "client_id": client.client_id,
            "client_name": client.name,
            "redirect_uris": client.redirect_uris,
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": client.token_endpoint_auth_method,
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use serde_json::Value;
    use tower::ServiceExt;

    use crate::oauth::test_state;

    async fn post_register(state: OAuthState, body: &str) -> (StatusCode, Value) {
        let app = router().with_state(state);
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/oauth/register")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_owned()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        (status, json)
    }

    #[tokio::test]
    async fn dcr_registers_and_persists_client() {
        let state = test_state();
        let store = state.store.clone();
        let (status, body) = post_register(
            state,
            r#"{"client_name":"Gemini web","redirect_uris":["https://oauth-redirect.googleusercontent.com/r/abc"]}"#,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let client_id = body["client_id"].as_str().unwrap();
        assert!(!client_id.is_empty());
        assert!(body.get("client_id_issued_at").is_none());
        assert_eq!(body["token_endpoint_auth_method"], "none");
        let stored = store.oauth_client_get(client_id).unwrap();
        assert!(stored.is_some());
    }

    #[tokio::test]
    async fn dcr_allows_omitted_client_name() {
        let (status, body) =
            post_register(test_state(), r#"{"redirect_uris":["https://a.test/cb"]}"#).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(body["client_name"], "");
    }

    #[tokio::test]
    async fn dcr_accepts_loopback_http_redirect_uri() {
        let (status, _) = post_register(
            test_state(),
            r#"{"client_name":"cli","redirect_uris":["http://127.0.0.1:1234/callback"]}"#,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    #[tokio::test]
    async fn dcr_rejects_non_https_redirect_uri() {
        for uri in ["ftp://a.test/cb", "http://a.test/cb"] {
            let (status, body) = post_register(
                test_state(),
                &format!(r#"{{"client_name":"a","redirect_uris":["{uri}"]}}"#),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(body["error"], "invalid_redirect_uri");
        }
    }

    #[tokio::test]
    async fn dcr_rejects_empty_redirect_uris() {
        let (status, body) =
            post_register(test_state(), r#"{"client_name":"a","redirect_uris":[]}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_redirect_uri");
    }

    #[tokio::test]
    async fn dcr_rejects_client_secret_auth_and_unsupported_grants_or_response_types() {
        let (status, body) = post_register(
            test_state(),
            r#"{"client_name":"a","redirect_uris":["https://a.test/cb"],"token_endpoint_auth_method":"client_secret_basic"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_client_metadata");

        for payload in [
            r#"{"client_name":"a","redirect_uris":["https://a.test/cb"],"grant_types":["client_credentials"]}"#,
            r#"{"client_name":"a","redirect_uris":["https://a.test/cb"],"grant_types":[]}"#,
            r#"{"client_name":"a","redirect_uris":["https://a.test/cb"],"response_types":[]}"#,
            r#"{"client_name":"a","redirect_uris":["https://a.test/cb"],"response_types":["token"]}"#,
        ] {
            let (status, body) = post_register(test_state(), payload).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(body["error"], "invalid_client_metadata");
        }
    }

    #[tokio::test]
    async fn dcr_rejects_oversized_metadata() {
        let long_name = "a".repeat(MAX_CLIENT_NAME_LEN + 1);
        let (status, body) = post_register(
            test_state(),
            &format!(r#"{{"client_name":"{long_name}","redirect_uris":["https://a.test/cb"]}}"#),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_client_metadata");

        let too_many_uris: Vec<String> = (0..=MAX_REDIRECT_URIS)
            .map(|i| format!(r#""https://a.test/cb/{i}""#))
            .collect();
        let (status, body) = post_register(
            test_state(),
            &format!(r#"{{"redirect_uris":[{}]}}"#, too_many_uris.join(",")),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_redirect_uri");
    }

    #[tokio::test]
    async fn dcr_enforces_total_client_cap() {
        let state = test_state();
        for i in 0..MAX_OAUTH_CLIENTS {
            state
                .store
                .oauth_client_insert(&OAuthClientInput {
                    client_id: format!("c-{i}"),
                    name: String::new(),
                    redirect_uris: vec!["https://a.test/cb".to_owned()],
                    token_endpoint_auth_method: "none".to_owned(),
                })
                .unwrap();
        }
        let (status, body) =
            post_register(state, r#"{"redirect_uris":["https://a.test/cb"]}"#).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["error"], "temporarily_unavailable");
    }
}
