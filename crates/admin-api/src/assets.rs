//! Embedded admin UI served from `target/admin-ui-dist`.

use axum::Router;
use axum::extract::Path;
use axum::http::header::{CONTENT_SECURITY_POLICY, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use rust_embed::RustEmbed;

const INDEX_FILE: &str = "index.html";
const UI_NOT_BUILT: &str = "admin UI not built: run cargo xtask dist";
const CONTENT_SECURITY_POLICY_VALUE: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; frame-ancestors 'none'";

#[derive(RustEmbed)]
#[folder = "../../target/admin-ui-dist/"]
#[allow_missing = true]
struct UiAssets;

fn content_type(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, extension)| extension) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("woff2") => "font/woff2",
        _ => "application/octet-stream",
    }
}

fn build_response(path: &str, data: std::borrow::Cow<'static, [u8]>) -> Response {
    (
        [
            (CONTENT_TYPE, HeaderValue::from_static(content_type(path))),
            (X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
            (
                CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(CONTENT_SECURITY_POLICY_VALUE),
            ),
        ],
        data.into_owned(),
    )
        .into_response()
}

fn not_built_response() -> Response {
    (StatusCode::SERVICE_UNAVAILABLE, UI_NOT_BUILT).into_response()
}

fn serve(path: &str) -> Option<Response> {
    let file = UiAssets::get(path)?;
    Some(build_response(path, file.data))
}

async fn index() -> Response {
    serve(INDEX_FILE).unwrap_or_else(not_built_response)
}

async fn asset(Path(path): Path<String>) -> Response {
    serve(&path).unwrap_or_else(|| StatusCode::NOT_FOUND.into_response())
}

pub(crate) fn router() -> Router {
    Router::new()
        .route("/", get(index))
        .route("/{*path}", get(asset))
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    use super::*;

    fn assert_security_headers(headers: &axum::http::HeaderMap, expected_content_type: &str) {
        assert_eq!(
            headers
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some(expected_content_type)
        );
        assert_eq!(
            headers
                .get(X_CONTENT_TYPE_OPTIONS)
                .and_then(|value| value.to_str().ok()),
            Some("nosniff")
        );
        assert_eq!(
            headers
                .get(CONTENT_SECURITY_POLICY)
                .and_then(|value| value.to_str().ok()),
            Some(CONTENT_SECURITY_POLICY_VALUE)
        );
    }

    #[test]
    fn content_type_maps_known_and_unknown_extensions() {
        assert_eq!(content_type("index.html"), "text/html; charset=utf-8");
        assert_eq!(
            content_type("bootstrap.js"),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(content_type("scomp_admin_ui_bg.wasm"), "application/wasm");
        assert_eq!(content_type("style.css"), "text/css; charset=utf-8");
        assert_eq!(content_type("favicon.svg"), "image/svg+xml");
        assert_eq!(content_type("font.woff2"), "font/woff2");
        assert_eq!(content_type("data.bin"), "application/octet-stream");
        assert_eq!(content_type("README"), "application/octet-stream");
    }

    #[tokio::test]
    async fn build_response_sets_headers_and_body() -> Result<(), Box<dyn std::error::Error>> {
        let response = build_response("scomp_admin_ui_bg.wasm", Cow::Borrowed(b"\0asm"));
        assert_eq!(response.status(), StatusCode::OK);
        assert_security_headers(response.headers(), "application/wasm");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        assert_eq!(body.as_ref(), b"\0asm");
        Ok(())
    }

    #[tokio::test]
    async fn not_built_response_returns_503_with_message() -> Result<(), Box<dyn std::error::Error>>
    {
        let response = not_built_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        assert_eq!(body.as_ref(), UI_NOT_BUILT.as_bytes());
        Ok(())
    }

    #[tokio::test]
    async fn router_serves_missing_asset_404_and_index() -> Result<(), Box<dyn std::error::Error>> {
        let app = router();

        let missing = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/__missing_asset__.js")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);

        let root = app
            .clone()
            .oneshot(Request::builder().uri("/").body(Body::empty())?)
            .await?;
        if UiAssets::get(INDEX_FILE).is_some() {
            assert_eq!(root.status(), StatusCode::OK);
            assert_security_headers(root.headers(), "text/html; charset=utf-8");

            for (uri, expected_content_type) in [
                ("/bootstrap.js", "text/javascript; charset=utf-8"),
                ("/scomp_admin_ui_bg.wasm", "application/wasm"),
                ("/style.css", "text/css; charset=utf-8"),
            ] {
                let response = app
                    .clone()
                    .oneshot(Request::builder().uri(uri).body(Body::empty())?)
                    .await?;
                assert_eq!(response.status(), StatusCode::OK);
                assert_security_headers(response.headers(), expected_content_type);
            }

            if UiAssets::get("favicon.svg").is_some() {
                let response = app
                    .clone()
                    .oneshot(Request::builder().uri("/favicon.svg").body(Body::empty())?)
                    .await?;
                assert_eq!(response.status(), StatusCode::OK);
                assert_security_headers(response.headers(), "image/svg+xml");
            }
        } else {
            assert_eq!(root.status(), StatusCode::SERVICE_UNAVAILABLE);
            let body = axum::body::to_bytes(root.into_body(), usize::MAX).await?;
            assert_eq!(body.as_ref(), UI_NOT_BUILT.as_bytes());
        }
        Ok(())
    }
}
