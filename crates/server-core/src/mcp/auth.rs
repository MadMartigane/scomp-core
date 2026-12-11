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

/// Lets a request through only when it carries the per-process internal token.
pub(crate) async fn require_internal_token(
    State(expected_hash): State<Arc<str>>,
    request: Request,
    next: Next,
) -> Response {
    match bearer(request.headers()) {
        Some(token) if hash_secret(token) == *expected_hash => next.run(request).await,
        _ => unauthorized(),
    }
}
