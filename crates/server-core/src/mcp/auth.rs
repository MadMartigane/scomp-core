//! Bearer-token middlewares in front of the MCP endpoints.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::header::{AUTHORIZATION, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use scomp_storage::{Store, hash_secret};

const BEARER_SCHEME: &str = "Bearer";

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    (scheme.eq_ignore_ascii_case(BEARER_SCHEME) && !token.trim().is_empty()).then(|| token.trim())
}

fn unauthorized() -> Response {
    let mut response = Response::new(axum::body::Body::empty());
    *response.status_mut() = StatusCode::UNAUTHORIZED;
    response.headers_mut().insert(
        WWW_AUTHENTICATE,
        axum::http::HeaderValue::from_static(BEARER_SCHEME),
    );
    response
}

/// Lets a request through only when it carries a live API token.
/// Test-only: production wiring uses [`require_mcp_auth`], which keeps the
/// same static-token compat path.
#[cfg(test)]
pub(crate) async fn require_api_token(
    State(store): State<Store>,
    request: Request,
    next: Next,
) -> Response {
    let Some(token) = bearer(request.headers()) else {
        return unauthorized();
    };
    match store.token_verify(token) {
        Ok(true) => next.run(request).await,
        Ok(false) => unauthorized(),
        Err(error) => {
            tracing::error!("API token verification failed: {error}");
            let mut response = Response::new(axum::body::Body::empty());
            *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
            response
        }
    }
}

/// OAuth resource-server binding for the dual Bearer middleware (D18).
/// `None` when OAuth is disabled: behavior stays byte-identical to today.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OAuthAuthInfo {
    pub issuer: String,
    pub resource: String,
}

/// Middleware state for the dual static-Bearer/OAuth token check.
#[derive(Clone)]
pub(crate) struct McpAuthState {
    pub store: Store,
    pub oauth: Option<OAuthAuthInfo>,
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

/// D18 401 shape: OAuth enabled → parameterized header (plus
/// `error="invalid_token"` when a token was presented but rejected);
/// disabled → legacy bare `Bearer`, byte-identical to today.
fn unauthorized_oauth(oauth: Option<&OAuthAuthInfo>, token_presented: bool) -> Response {
    let Some(oauth) = oauth else {
        return unauthorized();
    };
    let mut value = format!(
        "Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource\"",
        oauth.issuer
    );
    if token_presented {
        value.push_str(" error=\"invalid_token\"");
    }
    let mut response = Response::new(axum::body::Body::empty());
    *response.status_mut() = StatusCode::UNAUTHORIZED;
    response.headers_mut().insert(
        WWW_AUTHENTICATE,
        axum::http::HeaderValue::from_str(&value)
            .unwrap_or_else(|_| axum::http::HeaderValue::from_static(BEARER_SCHEME)),
    );
    response
}

/// Lets a request through with a static API token (compat path, checked
/// first) or, when OAuth is enabled, a valid OAuth access token bound to
/// the configured resource.
pub(crate) async fn require_mcp_auth(
    State(state): State<McpAuthState>,
    request: Request,
    next: Next,
) -> Response {
    let Some(token) = bearer(request.headers()) else {
        return unauthorized_oauth(state.oauth.as_ref(), false);
    };
    match state.store.token_verify(token) {
        Ok(true) => return next.run(request).await,
        Ok(false) => {}
        Err(error) => {
            tracing::error!("API token verification failed: {error}");
            let mut response = Response::new(axum::body::Body::empty());
            *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
            return response;
        }
    }
    if let Some(oauth) = &state.oauth {
        match state.store.oauth_access_token_verify(
            &hash_secret(token),
            &oauth.resource,
            now_secs(),
        ) {
            Ok(Some(_)) => return next.run(request).await,
            Ok(None) => {}
            Err(error) => {
                tracing::error!("OAuth token verification failed: {error}");
                let mut response = Response::new(axum::body::Body::empty());
                *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
                return response;
            }
        }
    }
    unauthorized_oauth(state.oauth.as_ref(), true)
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (&a, &b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

/// Lets a request through only when it carries the per-process internal token.
pub(crate) async fn require_internal_token(
    State(expected_hash): State<Arc<str>>,
    request: Request,
    next: Next,
) -> Response {
    match bearer(request.headers()) {
        Some(token)
            if constant_time_eq(hash_secret(token).as_bytes(), expected_hash.as_bytes()) =>
        {
            next.run(request).await
        }
        _ => unauthorized(),
    }
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::body::Body;
    use axum::http::{HeaderValue, Request};
    use axum::middleware::from_fn_with_state;
    use axum::routing::get;
    use tower::ServiceExt;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn headers_with_auth(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_str(value).unwrap());
        headers
    }

    async fn assert_auth(app: &Router, auth: Option<&str>, expected: StatusCode) -> TestResult {
        let mut builder = Request::builder().uri("/");
        if let Some(auth) = auth {
            builder = builder.header(AUTHORIZATION, auth);
        }
        let response = app.clone().oneshot(builder.body(Body::empty())?).await?;
        assert_eq!(response.status(), expected);
        if expected == StatusCode::UNAUTHORIZED {
            assert_eq!(
                response
                    .headers()
                    .get(WWW_AUTHENTICATE)
                    .and_then(|value| value.to_str().ok()),
                Some("Bearer")
            );
        }
        Ok(())
    }

    #[test]
    fn constant_time_eq_compares_bytes() {
        assert!(constant_time_eq(b"abcdef", b"abcdef"));
        assert!(!constant_time_eq(b"xbcdef", b"abcdef"));
        assert!(!constant_time_eq(b"abcdex", b"abcdef"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
    }

    #[test]
    fn bearer_parses_valid_and_rejects_invalid_headers() {
        assert_eq!(bearer(&HeaderMap::new()), None);
        assert_eq!(
            bearer(&headers_with_auth("Bearer tok-123")),
            Some("tok-123")
        );
        assert_eq!(
            bearer(&headers_with_auth("bearer tok-123")),
            Some("tok-123")
        );
        assert_eq!(
            bearer(&headers_with_auth("BEARER   tok-123  ")),
            Some("tok-123")
        );
        assert_eq!(bearer(&headers_with_auth("Bearer ")), None);
        assert_eq!(bearer(&headers_with_auth("Bearer    ")), None);
        assert_eq!(bearer(&headers_with_auth("Basic dXNlcjpwYXNz")), None);
        assert_eq!(bearer(&headers_with_auth("BearerNoSpace")), None);
    }

    #[tokio::test]
    async fn require_api_token_enforces_valid_and_revoked_tokens() -> TestResult {
        let store = Store::open_in_memory()?;
        let (created, plaintext) = store.token_create("test-token")?;

        let app = Router::new()
            .route("/", get(|| async { StatusCode::OK }))
            .layer(from_fn_with_state(store.clone(), require_api_token));

        assert_auth(&app, None, StatusCode::UNAUTHORIZED).await?;
        assert_auth(&app, Some("Bearer wrong-token"), StatusCode::UNAUTHORIZED).await?;

        let auth_value = format!("Bearer {plaintext}");
        assert_auth(&app, Some(&auth_value), StatusCode::OK).await?;

        assert!(store.token_revoke(created.id)?);
        assert_auth(&app, Some(&auth_value), StatusCode::UNAUTHORIZED).await?;

        Ok(())
    }

    #[tokio::test]
    async fn require_internal_token_checks_expected_hash() -> TestResult {
        let expected_hash: Arc<str> = Arc::from(hash_secret("internal-secret"));
        let app = Router::new()
            .route("/", get(|| async { StatusCode::OK }))
            .layer(from_fn_with_state(expected_hash, require_internal_token));

        assert_auth(&app, None, StatusCode::UNAUTHORIZED).await?;
        assert_auth(&app, Some("Bearer wrong-secret"), StatusCode::UNAUTHORIZED).await?;
        assert_auth(&app, Some("Bearer internal-secret"), StatusCode::OK).await?;

        Ok(())
    }

    fn oauth_info() -> OAuthAuthInfo {
        OAuthAuthInfo {
            issuer: "http://127.0.0.1:8787".to_owned(),
            resource: "http://127.0.0.1:8787/mcp".to_owned(),
        }
    }

    async fn www_authenticate(
        app: &Router,
        auth: Option<&str>,
    ) -> Result<Option<String>, Box<dyn std::error::Error>> {
        let mut builder = Request::builder().uri("/");
        if let Some(auth) = auth {
            builder = builder.header(AUTHORIZATION, auth);
        }
        let response = app.clone().oneshot(builder.body(Body::empty())?).await?;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        Ok(response
            .headers()
            .get(WWW_AUTHENTICATE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned))
    }

    #[tokio::test]
    async fn require_mcp_auth_disabled_mode_is_byte_identical() -> TestResult {
        let store = Store::open_in_memory()?;
        let (_, plaintext) = store.token_create("static-token")?;
        let app = Router::new()
            .route("/", get(|| async { StatusCode::OK }))
            .layer(from_fn_with_state(
                McpAuthState {
                    store: store.clone(),
                    oauth: None,
                },
                require_mcp_auth,
            ));

        // No token and wrong token: legacy bare `Bearer`, exactly as today.
        assert_eq!(
            www_authenticate(&app, None).await?,
            Some("Bearer".to_owned())
        );
        assert_eq!(
            www_authenticate(&app, Some("Bearer wrong")).await?,
            Some("Bearer".to_owned())
        );
        // Static tokens keep working unchanged.
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/")
                    .header(AUTHORIZATION, format!("Bearer {plaintext}"))
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        Ok(())
    }

    #[tokio::test]
    async fn require_mcp_auth_enabled_accepts_oauth_and_static_tokens() -> TestResult {
        let store = Store::open_in_memory()?;
        let (_, plaintext) = store.token_create("static-token")?;
        let pair = store.oauth_token_issue(
            "client-1",
            "http://127.0.0.1:8787/mcp",
            "mcp",
            scomp_storage::OAuthTokenTtl {
                access_secs: 3600,
                refresh_secs: 2_592_000,
            },
            now_secs(),
        )?;
        let app = Router::new()
            .route("/", get(|| async { StatusCode::OK }))
            .layer(from_fn_with_state(
                McpAuthState {
                    store: store.clone(),
                    oauth: Some(oauth_info()),
                },
                require_mcp_auth,
            ));

        // OAuth access token bound to the resource is accepted.
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/")
                    .header(AUTHORIZATION, format!("Bearer {}", pair.access_token))
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        // Static Bearer tokens are still accepted (compat path).
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/")
                    .header(AUTHORIZATION, format!("Bearer {plaintext}"))
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::OK);

        // No token: resource_metadata without error parameter.
        assert_eq!(
            www_authenticate(&app, None).await?,
            Some(
                "Bearer resource_metadata=\"http://127.0.0.1:8787/.well-known/oauth-protected-resource\""
                    .to_owned()
            )
        );
        // Presented but rejected token: adds error="invalid_token".
        assert_eq!(
            www_authenticate(&app, Some("Bearer wrong")).await?,
            Some(
                "Bearer resource_metadata=\"http://127.0.0.1:8787/.well-known/oauth-protected-resource\" error=\"invalid_token\""
                    .to_owned()
            )
        );
        Ok(())
    }

    #[tokio::test]
    async fn require_mcp_auth_enabled_rejects_wrong_resource_token() -> TestResult {
        let store = Store::open_in_memory()?;
        let pair = store.oauth_token_issue(
            "client-1",
            "http://other.test/mcp",
            "mcp",
            scomp_storage::OAuthTokenTtl {
                access_secs: 3600,
                refresh_secs: 2_592_000,
            },
            now_secs(),
        )?;
        let app = Router::new()
            .route("/", get(|| async { StatusCode::OK }))
            .layer(from_fn_with_state(
                McpAuthState {
                    store: store.clone(),
                    oauth: Some(oauth_info()),
                },
                require_mcp_auth,
            ));
        // Token bound to a different resource is refused with the D18 header.
        let header = www_authenticate(&app, Some(&format!("Bearer {}", pair.access_token))).await?;
        assert!(header.is_some_and(|value| value.contains("error=\"invalid_token\"")));
        Ok(())
    }
}
