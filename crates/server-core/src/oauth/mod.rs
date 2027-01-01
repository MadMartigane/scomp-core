//! Embedded OAuth 2.1 authorization server (AS) protocol module (D13-D19).
//!
//! Discovery and registration endpoints are merged into the MCP router
//! after the auth layer so they stay reachable without a Bearer token
//! (D19). `/authorize` and `/token` land in the next increment.

pub mod metadata;
pub mod pkce;
pub mod register;

use std::collections::HashMap;

use axum::Router;
use scomp_storage::Store;

use crate::config::{OAuthConfig, PreregisteredClient};

/// Shared authorization-server state, built once at startup. T5 wires it
/// into `start_serve`; tests construct it directly.
#[derive(Clone)]
pub struct OAuthState {
    pub store: Store,
    pub issuer: String,
    pub resource: String,
    pub preregistered_clients: HashMap<String, PreregisteredClient>,
}

impl OAuthState {
    /// Builds the state from the resolved issuer/resource and the `[oauth]`
    /// config section (preregistered clients indexed by `client_id`).
    pub fn new(store: Store, issuer: String, resource: String, config: &OAuthConfig) -> Self {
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
        }
    }
}

/// OAuth endpoints router. Merge after the auth layer so the endpoints
/// stay public (D19).
pub fn router(state: OAuthState) -> Router {
    metadata::router()
        .merge(register::router())
        .with_state(state)
}

#[cfg(test)]
pub(crate) fn test_state() -> OAuthState {
    OAuthState::new(
        scomp_storage::Store::open_in_memory().unwrap(),
        "http://127.0.0.1:8787".to_owned(),
        "http://127.0.0.1:8787/mcp".to_owned(),
        &OAuthConfig::default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_indexes_preregistered_clients_by_client_id() {
        let config = OAuthConfig {
            clients: vec![PreregisteredClient {
                client_id: "gemini-web".to_owned(),
                name: "Gemini web".to_owned(),
                redirect_uris: vec!["https://example.com/cb".to_owned()],
            }],
            ..OAuthConfig::default()
        };
        let state = OAuthState::new(
            scomp_storage::Store::open_in_memory().unwrap(),
            "https://scomp.baudchon.net".to_owned(),
            "https://scomp.baudchon.net/mcp".to_owned(),
            &config,
        );
        assert!(state.preregistered_clients.contains_key("gemini-web"));
        assert!(!state.preregistered_clients.contains_key("unknown"));
    }
}
