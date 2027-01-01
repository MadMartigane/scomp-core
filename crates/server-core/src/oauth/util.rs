//! OAuth-shared helpers.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

/// Maximum number of distinct client IP buckets tracked by [`RateLimiter`].
const MAX_TRACKED_KEYS: usize = 4096;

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

/// Builds a JSON response carrying `Cache-Control: no-store`.
pub(crate) fn json_no_store_response(status: StatusCode, value: serde_json::Value) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    (status, headers, Json(value)).into_response()
}

/// Builds a JSON OAuth error response carrying `Cache-Control: no-store`.
pub(crate) fn oauth_error_response(status: StatusCode, code: &str) -> Response {
    json_no_store_response(status, serde_json::json!({ "error": code }))
}

/// Dependency-free in-memory per-IP fixed-window rate limiter for public OAuth
/// endpoints. Requests without `ConnectInfo` share the `None` bucket.
#[derive(Clone)]
pub(crate) struct RateLimiter {
    inner: Arc<Mutex<HashMap<Option<IpAddr>, RateWindow>>>,
    max_requests: usize,
    window: Duration,
    max_keys: usize,
}

struct RateWindow {
    started: Instant,
    count: usize,
}

impl RateLimiter {
    pub(crate) fn new(max_requests: usize, window: Duration) -> Self {
        Self::with_max_keys(max_requests, window, MAX_TRACKED_KEYS)
    }

    pub(crate) fn with_max_keys(max_requests: usize, window: Duration, max_keys: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            max_requests,
            window,
            max_keys,
        }
    }

    pub(crate) fn allow(&self, key: Option<IpAddr>) -> bool {
        let now = Instant::now();
        let mut map = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = map.get_mut(&key) {
            if now.duration_since(entry.started) >= self.window {
                entry.started = now;
                entry.count = 1;
                return true;
            }
            if entry.count >= self.max_requests {
                return false;
            }
            entry.count += 1;
            return true;
        }
        // Evict expired entries before tracking a new key so memory stays bounded.
        map.retain(|_, entry| now.duration_since(entry.started) < self.window);
        if map.len() >= self.max_keys {
            return false;
        }
        map.insert(
            key,
            RateWindow {
                started: now,
                count: 1,
            },
        );
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn rate_limiter_enforces_cap_and_isolates_ips() {
        let limiter = RateLimiter::new(2, Duration::from_secs(60));
        let ip_a = Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)));
        let ip_b = Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)));

        assert!(limiter.allow(ip_a));
        assert!(limiter.allow(ip_a));
        assert!(!limiter.allow(ip_a));

        // A different IP has its own bucket.
        assert!(limiter.allow(ip_b));
        assert!(limiter.allow(ip_b));
        assert!(!limiter.allow(ip_b));
    }

    #[test]
    fn rate_limiter_rolls_over_after_window() {
        let limiter = RateLimiter::new(1, Duration::from_millis(20));
        let ip = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));

        assert!(limiter.allow(ip));
        assert!(!limiter.allow(ip));
        std::thread::sleep(Duration::from_millis(30));
        assert!(limiter.allow(ip));
    }

    #[test]
    fn rate_limiter_bounds_tracked_keys_and_evicts_expired() {
        let limiter = RateLimiter::with_max_keys(1, Duration::from_millis(20), 2);
        let ip1 = Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)));
        let ip2 = Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)));
        let ip3 = Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 3)));

        assert!(limiter.allow(ip1));
        assert!(limiter.allow(ip2));
        assert!(!limiter.allow(ip3));

        std::thread::sleep(Duration::from_millis(30));
        assert!(limiter.allow(ip3));
    }
}
