//! Admin HTTP API of Scomp Core: login, API tokens, memory and conversations, plus the embedded UI.
#![forbid(unsafe_code)]

mod assets;
mod auth;
mod router_routes;
mod routes;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use argon2::Argon2;
use argon2::password_hash::PasswordHasher;
use argon2::password_hash::phc::PasswordHash;
use scomp_storage::Store;

/// Errors raised while preparing the admin password.
#[derive(Debug, thiserror::Error)]
pub enum AdminError {
    #[error("password hashing failed: {0}")]
    Hash(String),
    #[error("admin.password_hash is not a valid Argon2 PHC string: {0}")]
    InvalidHash(String),
}

/// Shared state of the admin API; cheap to clone.
#[derive(Clone)]
pub struct AdminState {
    store: Store,
    password_hash: Option<Arc<str>>,
    sessions: Arc<Mutex<HashMap<String, Instant>>>,
}

impl AdminState {
    /// Builds the state; a configured hash must be a valid PHC string.
    pub fn new(store: Store, password_hash: Option<String>) -> Result<AdminState, AdminError> {
        if let Some(hash) = &password_hash {
            PasswordHash::new(hash).map_err(|error| AdminError::InvalidHash(error.to_string()))?;
        }
        Ok(AdminState {
            store,
            password_hash: password_hash.map(Arc::from),
            sessions: Arc::default(),
        })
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
