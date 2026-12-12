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

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use axum::Router;
    use axum::http::HeaderValue;
    use axum::middleware::from_fn_with_state;
    use axum::routing::get;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn headers_with_auth(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_str(value).unwrap());
        headers
    }

    async fn send_get(addr: SocketAddr, auth_header: Option<&str>) -> std::io::Result<String> {
        let mut stream = TcpStream::connect(addr).await?;
        let mut request =
            String::from("GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
        if let Some(auth) = auth_header {
            request.push_str("Authorization: ");
            request.push_str(auth);
            request.push_str("\r\n");
        }
        request.push_str("\r\n");
        stream.write_all(request.as_bytes()).await?;
        let mut response = String::new();
        stream.read_to_string(&mut response).await?;
        Ok(response)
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
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let missing = send_get(addr, None).await?;
        assert!(missing.starts_with("HTTP/1.1 401"));
        assert!(
            missing
                .lines()
                .any(|line| line.eq_ignore_ascii_case("www-authenticate: Bearer"))
        );

        let wrong = send_get(addr, Some("Bearer wrong-token")).await?;
        assert!(wrong.starts_with("HTTP/1.1 401"));

        let auth_value = format!("Bearer {plaintext}");
        let valid = send_get(addr, Some(&auth_value)).await?;
        assert!(valid.starts_with("HTTP/1.1 200"));

        assert!(store.token_revoke(created.id)?);
        let revoked = send_get(addr, Some(&auth_value)).await?;
        assert!(revoked.starts_with("HTTP/1.1 401"));

        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn require_internal_token_checks_expected_hash() -> TestResult {
        let expected_hash: Arc<str> = Arc::from(hash_secret("internal-secret"));
        let app = Router::new()
            .route("/", get(|| async { StatusCode::OK }))
            .layer(from_fn_with_state(expected_hash, require_internal_token));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let missing = send_get(addr, None).await?;
        assert!(missing.starts_with("HTTP/1.1 401"));
        assert!(
            missing
                .lines()
                .any(|line| line.eq_ignore_ascii_case("www-authenticate: Bearer"))
        );

        let wrong = send_get(addr, Some("Bearer wrong-secret")).await?;
        assert!(wrong.starts_with("HTTP/1.1 401"));

        let valid = send_get(addr, Some("Bearer internal-secret")).await?;
        assert!(valid.starts_with("HTTP/1.1 200"));

        server.abort();
        Ok(())
    }
}
