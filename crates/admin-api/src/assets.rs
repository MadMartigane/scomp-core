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
        _ => "application/octet-stream",
    }
}

fn serve(path: &str) -> Option<Response> {
    let file = UiAssets::get(path)?;
    Some(
        (
            [
                (CONTENT_TYPE, HeaderValue::from_static(content_type(path))),
                (X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
                (
                    CONTENT_SECURITY_POLICY,
                    HeaderValue::from_static(CONTENT_SECURITY_POLICY_VALUE),
                ),
            ],
            file.data.into_owned(),
        )
            .into_response(),
    )
}

async fn index() -> Response {
    serve(INDEX_FILE)
        .unwrap_or_else(|| (StatusCode::SERVICE_UNAVAILABLE, UI_NOT_BUILT).into_response())
}

async fn asset(Path(path): Path<String>) -> Response {
    serve(&path).unwrap_or_else(|| StatusCode::NOT_FOUND.into_response())
}

pub(crate) fn router() -> Router {
    Router::new()
        .route("/", get(index))
        .route("/{*path}", get(asset))
}
