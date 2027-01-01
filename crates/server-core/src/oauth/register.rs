//! RFC 7591 Dynamic Client Registration: `POST /oauth/register`.
//! Public clients only (`token_endpoint_auth_method = "none"`), PKCE-bound.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::Router;
use serde::Deserialize;
use serde_json::{Value, json};
use scomp_storage::{OAuthClientInput, random_hex};

use super::OAuthState;

/// Random bytes for a generated DCR `client_id`.
const CLIENT_ID_RANDOM_BYTES: usize = 16;

#[derive(Deserialize)]
struct RegisterRequest {
    client_name: String,
    redirect_uris: Vec<String>,
    grant_types: Option<Vec<String>>,
    token_endpoint_auth_method: Option<String>,
}

type ApiResult<T> = Result<T, (StatusCode, Json<Value>)>;

fn oauth_error(status: StatusCode, code: &str) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "error": code })))
}

/// DCR routes (public, no Bearer token required).
pub fn router() -> Router<OAuthState> {
    Router::new().route("/oauth/register", post(register))
}

async fn register(
    State(state): State<OAuthState>,
    Json(body): Json<RegisterRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    if body.redirect_uris.is_empty()
        || body.redirect_uris.iter().any(|uri| {
            crate::config::validate_oauth_url(uri, "oauth.clients.redirect_uris").is_err()
        })
    {
        return Err(oauth_error(StatusCode::BAD_REQUEST, "invalid_redirect_uri"));
    }
    if let Some(grants) = &body.grant_types {
        if grants
            .iter()
            .any(|grant| grant != "authorization_code" && grant != "refresh_token")
        {
            return Err(oauth_error(
                StatusCode::BAD_REQUEST,
                "invalid_client_metadata",
            ));
        }
    }
    if let Some(method) = &body.token_endpoint_auth_method {
        if method != "none" {
            return Err(oauth_error(
                StatusCode::BAD_REQUEST,
                "invalid_client_metadata",
            ));
        }
    }
    let client_id = random_hex(CLIENT_ID_RANDOM_BYTES)
        .map_err(|_| oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error"))?;
    let client = state
        .store
        .oauth_client_insert(&OAuthClientInput {
            client_id,
            name: body.client_name,
            redirect_uris: body.redirect_uris,
            token_endpoint_auth_method: "none".to_owned(),
        })
        .map_err(|_| oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error"))?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "client_id": client.client_id,
            "client_id_issued_at": client.created_at,
            "client_name": client.name,
            "redirect_uris": client.redirect_uris,
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": client.token_endpoint_auth_method,
        })),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use scomp_storage::Store;
    use tower::ServiceExt;

    use crate::config::OAuthConfig;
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
        assert!(body["client_id_issued_at"].is_string());
        assert_eq!(body["token_endpoint_auth_method"], "none");
        let stored = store.oauth_client_get(client_id).unwrap();
        assert!(stored.is_some());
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
                &format!(
                    r#"{{"client_name":"a","redirect_uris":["{uri}"]}}"#
                ),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(body["error"], "invalid_redirect_uri");
        }
    }

    #[tokio::test]
    async fn dcr_rejects_empty_redirect_uris() {
        let (status, body) = post_register(
            test_state(),
            r#"{"client_name":"a","redirect_uris":[]}"#,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_redirect_uri");
    }

    #[tokio::test]
    async fn dcr_rejects_client_secret_auth_and_unsupported_grants() {
        let (status, body) = post_register(
            test_state(),
            r#"{"client_name":"a","redirect_uris":["https://a.test/cb"],"token_endpoint_auth_method":"client_secret_basic"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_client_metadata");

        let (status, body) = post_register(
            test_state(),
            r#"{"client_name":"a","redirect_uris":["https://a.test/cb"],"grant_types":["client_credentials"]}"#,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_client_metadata");
    }

    #[test]
    fn state_constructs_from_config() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        let admin = scomp_admin_api::AdminState::new(store.clone(), None, dir.path().to_path_buf())
            .unwrap();
        let _ = OAuthState::new(
            store,
            "https://scomp.baudchon.net".to_owned(),
            "https://scomp.baudchon.net/mcp".to_owned(),
            &OAuthConfig::default(),
            admin,
            None,
        );
    }
}
