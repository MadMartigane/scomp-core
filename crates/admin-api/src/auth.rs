//! Admin login, in-memory sessions and the guard protecting the API.

use std::time::{Duration, Instant};

use argon2::Argon2;
use argon2::password_hash::PasswordVerifier;
use argon2::password_hash::phc::PasswordHash;
use axum::Json;
use axum::extract::{Request, State};
use axum::http::header::{COOKIE, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use scomp_storage::random_hex;

use crate::AdminState;
use crate::routes::ApiError;

const SESSION_COOKIE: &str = "scomp_admin";
const SESSION_TTL: Duration = Duration::from_secs(28800);
const SESSION_ID_BYTES: usize = 32;
const COOKIE_ATTRIBUTES: &str = "HttpOnly; SameSite=Strict; Path=/";

#[derive(serde::Deserialize)]
pub(crate) struct LoginBody {
    password: String,
}

fn session_cookie(value: &str, max_age: Duration) -> Result<HeaderValue, ApiError> {
    let cookie = format!(
        "{SESSION_COOKIE}={value}; {COOKIE_ATTRIBUTES}; Max-Age={}",
        max_age.as_secs()
    );
    HeaderValue::from_str(&cookie).map_err(|_| ApiError::internal("invalid session cookie"))
}

fn session_id(headers: &HeaderMap) -> Option<&str> {
    let prefix = format!("{SESSION_COOKIE}=");
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|pair| pair.trim().strip_prefix(prefix.as_str()))
}

impl AdminState {
    fn create_session(&self) -> Result<String, ApiError> {
        let id = random_hex(SESSION_ID_BYTES).map_err(ApiError::from)?;
        self.lock_sessions()
            .insert(id.clone(), Instant::now() + SESSION_TTL);
        Ok(id)
    }

    /// Purges expired sessions, then tells whether the request carries a live one.
    fn is_authenticated(&self, headers: &HeaderMap) -> bool {
        let now = Instant::now();
        let mut sessions = self.lock_sessions();
        sessions.retain(|_, expiry| *expiry > now);
        session_id(headers).is_some_and(|id| sessions.contains_key(id))
    }

    fn lock_sessions(
        &self,
    ) -> std::sync::MutexGuard<'_, std::collections::HashMap<String, Instant>> {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

pub(crate) async fn login(
    State(state): State<AdminState>,
    Json(body): Json<LoginBody>,
) -> Result<Response, ApiError> {
    let hash = state.password_hash.clone().ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "admin password not configured",
        )
    })?;
    let verified = tokio::task::spawn_blocking(move || {
        PasswordHash::new(&hash)
            .map(|parsed| {
                Argon2::default()
                    .verify_password(body.password.as_bytes(), &parsed)
                    .is_ok()
            })
            .unwrap_or(false)
    })
    .await
    .map_err(|error| {
        tracing::error!(%error, "password verification task failed");
        ApiError::internal("internal error")
    })?;
    if !verified {
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, "invalid password"));
    }
    let cookie = session_cookie(&state.create_session()?, SESSION_TTL)?;
    Ok((StatusCode::NO_CONTENT, [(SET_COOKIE, cookie)]).into_response())
}

pub(crate) async fn logout(
    State(state): State<AdminState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if let Some(id) = session_id(&headers) {
        state.lock_sessions().remove(id);
    }
    let cookie = session_cookie("", Duration::ZERO)?;
    Ok((StatusCode::NO_CONTENT, [(SET_COOKIE, cookie)]).into_response())
}

pub(crate) async fn session() -> StatusCode {
    StatusCode::NO_CONTENT
}

/// Rejects API calls that carry no live session.
pub(crate) async fn require_session(
    State(state): State<AdminState>,
    request: Request,
    next: Next,
) -> Response {
    if state.is_authenticated(request.headers()) {
        next.run(request).await
    } else {
        ApiError::new(StatusCode::UNAUTHORIZED, "not authenticated").into_response()
    }
}
