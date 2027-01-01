//! OAuth-shared helpers.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

/// Error returned when a query string or form body contains a duplicate key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DuplicateParam;

/// Parses a query string or `application/x-www-form-urlencoded` body, rejecting
/// duplicate parameter keys (RFC 6749 §3.1/§3.2).
pub(crate) fn parse_form(input: &[u8]) -> Result<HashMap<String, String>, DuplicateParam> {
    let mut map = HashMap::new();
    for (key, value) in form_urlencoded::parse(input) {
        if map.contains_key(key.as_ref()) {
            return Err(DuplicateParam);
        }
        map.insert(key.into_owned(), value.into_owned());
    }
    Ok(map)
}

/// Builds a JSON OAuth error response carrying `Cache-Control: no-store`.
pub(crate) fn oauth_error_response(status: StatusCode, code: &str) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    (status, headers, Json(serde_json::json!({ "error": code }))).into_response()
}

/// Dependency-free in-memory fixed-window rate limiter for public OAuth
/// endpoints.
#[derive(Clone)]
pub(crate) struct RateLimiter {
    inner: Arc<Mutex<RateWindow>>,
    max_requests: usize,
    window: Duration,
}

struct RateWindow {
    started: Instant,
    count: usize,
}

impl RateLimiter {
    pub(crate) fn new(max_requests: usize, window: Duration) -> Self {
        Self {
            inner: Arc::new(Mutex::new(RateWindow {
                started: Instant::now(),
                count: 0,
            })),
            max_requests,
            window,
        }
    }

    pub(crate) fn allow(&self) -> bool {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.started.elapsed() >= self.window {
            guard.started = Instant::now();
            guard.count = 0;
        }
        if guard.count >= self.max_requests {
            return false;
        }
        guard.count += 1;
        true
    }
}
