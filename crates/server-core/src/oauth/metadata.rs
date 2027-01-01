//! Discovery documents: RFC 9728 protected-resource metadata (root and
//! path-insertion variants) and RFC 8414 authorization-server metadata.

use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::routing::get;
use serde_json::{Value, json};

use super::OAuthState;

/// Discovery routes (public, no Bearer token required).
pub fn router() -> Router<OAuthState> {
    Router::new()
        .route(
            "/.well-known/oauth-protected-resource",
            get(protected_resource),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(protected_resource),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(authorization_server),
        )
}

/// RFC 9728 §3.1 protected-resource metadata. Both well-known variants
/// (root and `/mcp` path insertion) serve this same document.
pub fn protected_resource_metadata(state: &OAuthState) -> Value {
    json!({
        "resource": state.resource.clone(),
        "authorization_servers": [state.issuer.clone()],
        "scopes_supported": ["mcp"],
        "bearer_methods_supported": ["header"],
    })
}

/// RFC 8414 authorization-server metadata.
pub fn authorization_server_metadata(state: &OAuthState) -> Value {
    json!({
        "issuer": state.issuer.clone(),
        "authorization_endpoint": format!("{}/oauth/authorize", state.issuer),
        "token_endpoint": format!("{}/oauth/token", state.issuer),
        "registration_endpoint": format!("{}/oauth/register", state.issuer),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "scopes_supported": ["mcp"],
        "authorization_response_iss_parameter_supported": true,
    })
}

async fn protected_resource(State(state): State<OAuthState>) -> Json<Value> {
    Json(protected_resource_metadata(&state))
}

async fn authorization_server(State(state): State<OAuthState>) -> Json<Value> {
    Json(authorization_server_metadata(&state))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oauth::test_state;

    #[test]
    fn protected_resource_metadata_exact_shape() {
        let state = test_state();
        assert_eq!(
            protected_resource_metadata(&state),
            json!({
                "resource": "http://127.0.0.1:8787/mcp",
                "authorization_servers": ["http://127.0.0.1:8787"],
                "scopes_supported": ["mcp"],
                "bearer_methods_supported": ["header"],
            })
        );
    }

    #[test]
    fn authorization_server_metadata_exact_shape() {
        let state = test_state();
        assert_eq!(
            authorization_server_metadata(&state),
            json!({
                "issuer": "http://127.0.0.1:8787",
                "authorization_endpoint": "http://127.0.0.1:8787/oauth/authorize",
                "token_endpoint": "http://127.0.0.1:8787/oauth/token",
                "registration_endpoint": "http://127.0.0.1:8787/oauth/register",
                "response_types_supported": ["code"],
                "grant_types_supported": ["authorization_code", "refresh_token"],
                "code_challenge_methods_supported": ["S256"],
                "token_endpoint_auth_methods_supported": ["none"],
                "scopes_supported": ["mcp"],
                "authorization_response_iss_parameter_supported": true,
            })
        );
    }
}
