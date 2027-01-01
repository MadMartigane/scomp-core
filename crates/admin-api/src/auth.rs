//! Admin login, in-memory sessions, the API guard and the reusable
//! session/password helpers shared with the OAuth authorize endpoints.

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

use crate::AdminError;
use crate::AdminState;
use crate::routes::ApiError;

/// Name of the admin session cookie: set on login, sent back on later requests.
const SESSION_COOKIE_NAME: &str = "scomp_admin";

/// Lifetime of an admin session, shared with the OAuth authorize login.
pub const SESSION_TTL: Duration = Duration::from_secs(28800);
const SESSION_ID_BYTES: usize = 32;
const COOKIE_ATTRIBUTES: &str = "HttpOnly; SameSite=Strict; Path=/";

#[derive(serde::Deserialize)]
pub(crate) struct LoginBody {
    password: String,
}

/// Builds the `Set-Cookie` header value for a session cookie.
///
/// The cookie carries the `HttpOnly; SameSite=Strict; Path=/` attributes,
/// optional `Secure` when `secure` is true, and the given `Max-Age`.
pub fn session_cookie_header(
    value: &str,
    max_age: Duration,
    secure: bool,
) -> Result<HeaderValue, AdminError> {
    let secure_attr = if secure { "; Secure" } else { "" };
    let cookie = format!(
        "{SESSION_COOKIE_NAME}={value}; {COOKIE_ATTRIBUTES}{secure_attr}; Max-Age={}",
        max_age.as_secs()
    );
    HeaderValue::from_str(&cookie).map_err(|error| AdminError::InvalidCookie(error.to_string()))
}

fn session_cookie(value: &str, max_age: Duration) -> Result<HeaderValue, ApiError> {
    session_cookie_header(value, max_age, false)
        .map_err(|_| ApiError::internal("invalid session cookie"))
}

fn session_id(headers: &HeaderMap) -> Option<&str> {
    let prefix = format!("{SESSION_COOKIE_NAME}=");
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|pair| pair.trim().strip_prefix(prefix.as_str()))
}

impl AdminState {
    /// Creates a new in-memory session and returns its id.
    ///
    /// Sessions live in the `Arc<Mutex<..>>` map shared by every `AdminState`
    /// clone, so a session created through one clone validates through the
    /// others (SSO between the admin API and the OAuth authorize endpoints).
    pub fn create_session(&self) -> Result<String, AdminError> {
        let id = random_hex(SESSION_ID_BYTES)
            .map_err(|error| AdminError::SessionId(error.to_string()))?;
        self.lock_sessions()
            .insert(id.clone(), Instant::now() + SESSION_TTL);
        Ok(id)
    }

    /// Purges expired sessions, then tells whether the request carries a live one.
    pub fn is_authenticated(&self, headers: &HeaderMap) -> bool {
        let now = Instant::now();
        let mut sessions = self.lock_sessions();
        sessions.retain(|_, expiry| *expiry > now);
        session_id(headers).is_some_and(|id| sessions.contains_key(id))
    }

    /// Verifies a password against the configured admin hash. Returns `Ok(None)`
    /// when no password hash is configured, `Ok(Some(false))` for invalid
    /// credentials or a malformed hash, and `Err` for a verification task
    /// infrastructure failure.
    pub async fn verify_password(
        &self,
        password: &str,
    ) -> Result<Option<bool>, tokio::task::JoinError> {
        let Some(hash) = self.password_hash.as_deref() else {
            return Ok(None);
        };
        crate::auth::verify_password(hash, password).await.map(Some)
    }

    fn lock_sessions(
        &self,
    ) -> std::sync::MutexGuard<'_, std::collections::HashMap<String, Instant>> {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Verifies `password` against an Argon2 PHC `hash` on a blocking thread.
///
/// Returns `Ok(false)` when the hash is malformed or the password does not
/// match. A verification task infrastructure failure is returned as `Err` so
/// callers can distinguish it from an authentication failure.
pub(crate) async fn verify_password(
    hash: &str,
    password: &str,
) -> Result<bool, tokio::task::JoinError> {
    let hash = hash.to_owned();
    let password = password.to_owned();
    tokio::task::spawn_blocking(move || {
        PasswordHash::new(&hash)
            .map(|parsed| {
                Argon2::default()
                    .verify_password(password.as_bytes(), &parsed)
                    .is_ok()
            })
            .unwrap_or(false)
    })
    .await
}

pub(crate) async fn login(
    State(state): State<AdminState>,
    Json(body): Json<LoginBody>,
) -> Result<Response, ApiError> {
    match state.verify_password(&body.password).await {
        Ok(None) => {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "admin password not configured",
            ));
        }
        Ok(Some(false)) => {
            return Err(ApiError::new(StatusCode::UNAUTHORIZED, "invalid password"));
        }
        Ok(Some(true)) => {}
        Err(error) => {
            tracing::error!(%error, "password verification task failed");
            return Err(ApiError::internal("internal error"));
        }
    }
    let session_id = state.create_session().map_err(|error| {
        tracing::error!(%error, "session creation failed");
        ApiError::internal("internal error")
    })?;
    let cookie = session_cookie(&session_id, SESSION_TTL)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use scomp_storage::Store;

    fn test_state(password: &str) -> AdminState {
        let store = Store::open_in_memory().unwrap();
        let hash = crate::hash_password(password).unwrap();
        AdminState::new(store, Some(hash), std::env::temp_dir()).unwrap()
    }

    /// Derives the `Cookie` request header pair from a `Set-Cookie` value.
    fn cookie_pair(set_cookie: &HeaderValue) -> HeaderValue {
        let value = set_cookie.to_str().unwrap();
        let pair = value.split(';').next().unwrap().trim();
        HeaderValue::from_str(pair).unwrap()
    }

    #[tokio::test]
    async fn verify_password_accepts_correct_password() {
        let hash = crate::hash_password("correct horse").unwrap();
        assert!(verify_password(&hash, "correct horse").await.unwrap());
    }

    #[tokio::test]
    async fn verify_password_rejects_credential_mismatch() {
        let hash = crate::hash_password("correct horse").unwrap();
        assert!(!verify_password(&hash, "wrong password").await.unwrap());
    }

    #[tokio::test]
    async fn verify_password_malformed_hash_is_auth_failure() {
        assert!(
            !verify_password("not-a-phc-string", "correct horse")
                .await
                .unwrap()
        );
    }

    #[test]
    fn session_cookie_roundtrip_through_cookie_header() {
        let state = test_state("correct horse");
        let id = state.create_session().unwrap();
        let set_cookie = session_cookie_header(&id, SESSION_TTL, false).unwrap();
        let raw = set_cookie.to_str().unwrap();
        let expected_prefix = format!("{SESSION_COOKIE_NAME}={id}");
        assert!(raw.starts_with(expected_prefix.as_str()));
        assert!(raw.contains("HttpOnly; SameSite=Strict; Path=/"));
        assert!(!raw.contains("; Secure"));
        let expected_max_age = format!("Max-Age={}", SESSION_TTL.as_secs());
        assert!(raw.contains(expected_max_age.as_str()));

        let secure_cookie = session_cookie_header(&id, SESSION_TTL, true).unwrap();
        assert!(secure_cookie.to_str().unwrap().contains("; Secure;"));

        let mut headers = HeaderMap::new();
        headers.insert(COOKIE, cookie_pair(&set_cookie));
        assert!(state.is_authenticated(&headers));

        // Without a cookie, or with an unknown session id, the request is rejected.
        assert!(!state.is_authenticated(&HeaderMap::new()));
        let mut foreign = HeaderMap::new();
        foreign.insert(
            COOKIE,
            HeaderValue::from_str(&format!("{SESSION_COOKIE_NAME}=unknown")).unwrap(),
        );
        assert!(!state.is_authenticated(&foreign));
    }

    #[test]
    fn cloned_states_share_the_session_map() {
        let state = test_state("correct horse");
        let clone = state.clone();
        let id = clone.create_session().unwrap();
        let set_cookie = session_cookie_header(&id, SESSION_TTL, false).unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(COOKIE, cookie_pair(&set_cookie));
        // A session created through one clone validates through the other.
        assert!(state.is_authenticated(&headers));
        assert!(clone.is_authenticated(&headers));
    }
}
