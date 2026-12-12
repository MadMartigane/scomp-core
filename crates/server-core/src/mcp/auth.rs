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
}
