//! Admin HTTP API of Scomp Core: login, API tokens, memory and conversations, plus the embedded UI.
#![forbid(unsafe_code)]

mod assets;
mod auth;
pub mod history;
mod router_routes;
mod routes;
mod runtime_status_routes;
mod task_types_routes;

pub use auth::{SESSION_COOKIE_NAME, session_cookie_header, verify_password};

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use argon2::Argon2;
use argon2::password_hash::PasswordHasher;
use argon2::password_hash::phc::PasswordHash;
use scomp_storage::Store;

pub use scomp_acp_bridge::{
    DEFAULT_HARNESS_WORKDIR, SUPPORTED_HARNESS_COMMANDS, WorkdirError, resolve_jailed_workdir,
};

/// Errors raised while preparing the admin state, password or session cookies.
#[derive(Debug, thiserror::Error)]
pub enum AdminError {
    #[error("password hashing failed: {0}")]
    Hash(String),
    #[error("admin.password_hash is not a valid Argon2 PHC string: {0}")]
    InvalidHash(String),
    #[error("invalid assistant workdir: {0}")]
    InvalidWorkdir(String),
    #[error("session id generation failed: {0}")]
    SessionId(String),
    #[error("invalid session cookie: {0}")]
    InvalidCookie(String),
}

/// Shared state of the admin API; cheap to clone.
#[derive(Clone)]
pub struct AdminState {
    store: Store,
    password_hash: Option<Arc<str>>,
    sessions: Arc<Mutex<HashMap<String, Instant>>>,
    base_workdir: Arc<PathBuf>,
    harness: Option<(Arc<str>, Arc<dyn scomp_acp_bridge::Harness>)>,
    active_task_counter: Option<Arc<AtomicU64>>,
}

impl AdminState {
    /// Builds the state; a configured hash must be a valid PHC string and `base_workdir` must be an existing directory.
    pub fn new(
        store: Store,
        password_hash: Option<String>,
        base_workdir: PathBuf,
    ) -> Result<AdminState, AdminError> {
        if let Some(hash) = &password_hash {
            PasswordHash::new(hash).map_err(|error| AdminError::InvalidHash(error.to_string()))?;
        }
        let canonical_workdir = std::fs::canonicalize(&base_workdir).map_err(|error| {
            AdminError::InvalidWorkdir(format!("{}: {error}", base_workdir.display()))
        })?;
        if !canonical_workdir.is_dir() {
            return Err(AdminError::InvalidWorkdir(format!(
                "{} is not a directory",
                canonical_workdir.display()
            )));
        }
        Ok(AdminState {
            store,
            password_hash: password_hash.map(Arc::from),
            sessions: Arc::default(),
            base_workdir: Arc::new(canonical_workdir),
            harness: None,
            active_task_counter: None,
        })
    }

    /// Attaches the active ACP harness so conversation history can be replayed via `session/load`.
    #[must_use]
    pub fn with_harness(
        mut self,
        harness_name: Arc<str>,
        harness: Arc<dyn scomp_acp_bridge::Harness>,
    ) -> Self {
        self.harness = Some((harness_name, harness));
        self
    }

    /// Attaches the active-task counter handle so the runtime status endpoint
    /// can report in-flight tasks without touching the task registry.
    #[must_use]
    pub fn with_active_task_counter(mut self, counter: Arc<AtomicU64>) -> Self {
        self.active_task_counter = Some(counter);
        self
    }
}

/// Hashes an admin password into an Argon2id PHC string.
pub fn hash_password(password: &str) -> Result<String, AdminError> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|hash| hash.to_string())
        .map_err(|error| AdminError::Hash(error.to_string()))
}

/// Builds the admin router: the JSON API and the embedded UI.
pub fn router(state: AdminState) -> axum::Router {
    axum::Router::new()
        .merge(routes::api(state))
        .merge(assets::router())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admin_state_rejects_missing_and_non_directory_workdirs() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        let missing = dir.path().join("missing");
        assert!(matches!(
            AdminState::new(store.clone(), None, missing),
            Err(AdminError::InvalidWorkdir(_))
        ));

        let file = dir.path().join("regular-file");
        std::fs::write(&file, b"hello").unwrap();
        assert!(matches!(
            AdminState::new(store, None, file),
            Err(AdminError::InvalidWorkdir(_))
        ));
    }
}
