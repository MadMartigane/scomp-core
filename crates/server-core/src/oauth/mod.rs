//! Embedded OAuth 2.1 authorization server (AS) protocol module (D13-D19).
//!
//! All endpoints are merged unconditionally after the protected routes have
//! received route-scoped auth, so they stay reachable without a Bearer token
//! (D19). When OAuth is disabled the public router is empty and the legacy
//! fallback auth behavior is retained.

pub mod authorize;
pub mod metadata;
pub mod register;
pub mod token;
pub(crate) mod util;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use scomp_admin_api::AdminState;
use scomp_storage::Store;
use tokio::sync::Semaphore;

use crate::config::{OAuthConfig, PreregisteredClient};
use util::RateLimiter;

/// Maximum concurrent Argon2 password verifications on `/oauth/authorize/login`.
const MAX_CONCURRENT_LOGINS: usize = 2;
/// Fixed-window rate limit for `/oauth/authorize/login`.
const LOGIN_RATE_LIMIT: usize = 20;
/// Fixed-window rate limit for `/oauth/register`.
const REGISTER_RATE_LIMIT: usize = 30;
const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);

/// Pending consent transaction between the authorize GET and the decision
/// POST (10-minute TTL, see `authorize`).
#[derive(Debug, Clone)]
pub struct PendingAuth {
    pub client_id: String,
    pub client_name: String,
    pub redirect_uri: String,
    pub resource: String,
    pub scope: String,
    pub code_challenge: String,
    pub state: Option<String>,
    pub created: Instant,
}

/// OAuth resource-server binding for the dual Bearer middleware (D18).
/// `None` when OAuth is disabled: behavior stays byte-identical to today.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OAuthAuthInfo {
    pub(crate) issuer: String,
    pub(crate) resource: String,
}

/// The public OAuth surfaces: middleware auth info + the public router to
/// merge unconditionally after route-scoped protection.
pub(crate) struct OAuthSurfaces {
    pub(crate) auth_info: OAuthAuthInfo,
    pub(crate) public_router: Router,
}

/// Shared authorization-server state, built once in `start_serve` (tests
/// construct it directly).
#[derive(Clone)]
pub struct OAuthState {
    pub store: Store,
    pub issuer: String,
    pub resource: String,
    pub preregistered_clients: HashMap<String, PreregisteredClient>,
    pub admin: AdminState,
    pub access_token_ttl_secs: u64,
    pub refresh_token_ttl_secs: u64,
    pub authorization_code_ttl_secs: u64,
    pub pending: Arc<Mutex<HashMap<String, PendingAuth>>>,
    pub(crate) login_semaphore: Arc<Semaphore>,
    pub(crate) login_limiter: RateLimiter,
    pub(crate) register_limiter: RateLimiter,
}

impl OAuthState {
    /// Builds the state from the resolved issuer/resource, the `[oauth]`
    /// config section (TTLs + preregistered clients) and the shared admin
    /// state (sessions + password hash for the authorize login form).
    pub fn new(
        store: Store,
        issuer: String,
        resource: String,
        config: &OAuthConfig,
        admin: AdminState,
    ) -> Self {
        let preregistered_clients = config
            .clients
            .iter()
            .map(|client| (client.client_id.clone(), client.clone()))
            .collect();
        Self {
            store,
            issuer,
            resource,
            preregistered_clients,
            admin,
            access_token_ttl_secs: config.access_token_ttl_secs,
            refresh_token_ttl_secs: config.refresh_token_ttl_secs,
            authorization_code_ttl_secs: config.authorization_code_ttl_secs,
            pending: Arc::new(Mutex::new(HashMap::new())),
            login_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_LOGINS)),
            login_limiter: RateLimiter::new(LOGIN_RATE_LIMIT, RATE_LIMIT_WINDOW),
            register_limiter: RateLimiter::new(REGISTER_RATE_LIMIT, RATE_LIMIT_WINDOW),
        }
    }

    /// Resolves the request `resource` (RFC 8707): omitted → configured
    /// default; provided → must equal the configured resource. Shared by
    /// authorize.rs and token.rs so the semantics cannot diverge.
    pub(crate) fn resolve_resource(&self, provided: Option<&str>) -> Option<String> {
        match provided {
            None => Some(self.resource.clone()),
            Some(resource) if resource == self.resource => Some(resource.to_owned()),
            Some(_) => None,
        }
    }
}

/// OAuth endpoints router. Merged unconditionally after the protected
/// routes receive route-scoped auth, so the endpoints stay public (D19).
pub fn router(state: OAuthState) -> Router {
    metadata::router()
        .merge(register::router())
        .merge(authorize::router())
        .merge(token::router())
        .with_state(state)
}

#[cfg(test)]
pub(crate) fn test_state() -> OAuthState {
    test_state_with_password(None)
}

#[cfg(test)]
pub(crate) fn test_state_with_password(password: Option<&str>) -> OAuthState {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory().unwrap();
    let hash = password.map(|value| scomp_admin_api::hash_password(value).unwrap());
    let admin = AdminState::new(store.clone(), hash, dir.path().to_path_buf()).unwrap();
    OAuthState::new(
        store,
        "http://127.0.0.1:8787".to_owned(),
        "http://127.0.0.1:8787/mcp".to_owned(),
        &OAuthConfig::default(),
        admin,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_indexes_preregistered_clients_by_client_id() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        let admin = AdminState::new(store.clone(), None, dir.path().to_path_buf()).unwrap();
        let config = OAuthConfig {
            clients: vec![PreregisteredClient {
                client_id: "gemini-web".to_owned(),
                name: "Gemini web".to_owned(),
                redirect_uris: vec!["https://example.com/cb".to_owned()],
            }],
            ..OAuthConfig::default()
        };
        let state = OAuthState::new(
            store,
            "https://scomp.baudchon.net".to_owned(),
            "https://scomp.baudchon.net/mcp".to_owned(),
            &config,
            admin,
        );
        assert!(state.preregistered_clients.contains_key("gemini-web"));
        assert!(!state.preregistered_clients.contains_key("unknown"));
    }
}
