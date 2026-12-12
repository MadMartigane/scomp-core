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
    use axum::http::HeaderValue;

    use super::*;

    #[test]
    fn constant_time_eq_compares_bytes() {
        assert!(constant_time_eq(b"abcdef", b"abcdef"));
        assert!(!constant_time_eq(b"xbcdef", b"abcdef"));
        assert!(!constant_time_eq(b"abcdex", b"abcdef"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
    }

    #[test]
    fn bearer_parses_authorization_header() {
        let mut headers = HeaderMap::new();
        assert_eq!(bearer(&headers), None);

        headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer secret-123"));
        assert_eq!(bearer(&headers), Some("secret-123"));

        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_static("bearer   secret-123  "),
        );
        assert_eq!(bearer(&headers), Some("secret-123"));

        headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer   "));
        assert_eq!(bearer(&headers), None);

        headers.insert(AUTHORIZATION, HeaderValue::from_static("Basic secret-123"));
        assert_eq!(bearer(&headers), None);
    }
}
