//! Internal MCP server giving the harness access to the shared `global` memory.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::middleware::from_fn_with_state;
use rmcp::handler::server::wrapper::{Json, Parameters};
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{schemars, tool, tool_router};
use scomp_storage::{GLOBAL_SECTOR, MemoryEntry, Store, StoreError, hash_secret, random_hex};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::RunError;
use crate::mcp::auth::require_internal_token;

const MAX_KEY_CHARS: usize = 256;
const INTERNAL_TOKEN_BYTES: usize = 32;

#[derive(Clone)]
pub(crate) struct MemoryServer {
    store: Store,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub(crate) struct KeyInput {
    /// Memory key.
    pub(crate) key: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub(crate) struct SetInput {
    /// Memory key, 1 to 256 characters.
    pub(crate) key: String,
    /// Content stored under the key.
    pub(crate) content: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub(crate) struct ListInput {
    /// Only keys starting with this prefix are listed.
    pub(crate) prefix: Option<String>,
}

#[derive(Serialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub(crate) struct MemoryRecord {
    pub(crate) sector_id: String,
    pub(crate) key: String,
    pub(crate) content: String,
    pub(crate) created_at: String,
    pub(crate) updated_at: String,
}

impl From<MemoryEntry> for MemoryRecord {
    fn from(entry: MemoryEntry) -> Self {
        Self {
            sector_id: entry.sector_id,
            key: entry.key,
            content: entry.content,
            created_at: entry.created_at,
            updated_at: entry.updated_at,
        }
    }
}

#[derive(Serialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub(crate) struct MemoryKey {
    pub(crate) key: String,
    pub(crate) updated_at: String,
}

#[derive(Serialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub(crate) struct MemoryKeys {
    pub(crate) entries: Vec<MemoryKey>,
}

#[derive(Serialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub(crate) struct MemoryDeleted {
    pub(crate) deleted: bool,
}

fn storage_error(error: StoreError) -> String {
    format!("storage error: {error}")
}

pub(crate) fn exec_memory_get(
    store: &Store,
    input: KeyInput,
) -> Result<Json<MemoryRecord>, String> {
    store
        .memory_get(GLOBAL_SECTOR, &input.key)
        .map_err(storage_error)?
        .map(|entry| Json(entry.into()))
        .ok_or_else(|| format!("no memory entry for key {}", input.key))
}

pub(crate) fn exec_memory_set(
    store: &Store,
    input: SetInput,
) -> Result<Json<MemoryRecord>, String> {
    let key_length = input.key.trim().chars().count();
    if key_length == 0 || input.key.chars().count() > MAX_KEY_CHARS {
        return Err(format!("key must be 1 to {MAX_KEY_CHARS} characters"));
    }
    store
        .memory_set(GLOBAL_SECTOR, &input.key, &input.content)
        .map(|entry| Json(entry.into()))
        .map_err(storage_error)
}

pub(crate) fn exec_memory_list(
    store: &Store,
    input: ListInput,
) -> Result<Json<MemoryKeys>, String> {
    let entries = store
        .memory_list(GLOBAL_SECTOR, input.prefix.as_deref())
        .map_err(storage_error)?
        .into_iter()
        .map(|entry| MemoryKey {
            key: entry.key,
            updated_at: entry.updated_at,
        })
        .collect();
    Ok(Json(MemoryKeys { entries }))
}

pub(crate) fn exec_memory_delete(
    store: &Store,
    input: KeyInput,
) -> Result<Json<MemoryDeleted>, String> {
    store
        .memory_delete(GLOBAL_SECTOR, &input.key)
        .map(|deleted| Json(MemoryDeleted { deleted }))
        .map_err(storage_error)
}

impl MemoryServer {
    pub(crate) fn new(store: Store) -> Self {
        Self { store }
    }
}

#[tool_router(server_handler)]
impl MemoryServer {
    #[tool(description = "Read one entry of the shared global memory by key.")]
    async fn memory_get(
        &self,
        Parameters(input): Parameters<KeyInput>,
    ) -> Result<Json<MemoryRecord>, String> {
        exec_memory_get(&self.store, input)
    }

    #[tool(description = "Create or update one entry of the shared global memory.")]
    async fn memory_set(
        &self,
        Parameters(input): Parameters<SetInput>,
    ) -> Result<Json<MemoryRecord>, String> {
        exec_memory_set(&self.store, input)
    }

    #[tool(description = "List the keys of the shared global memory, optionally by prefix.")]
    async fn memory_list(
        &self,
        Parameters(input): Parameters<ListInput>,
    ) -> Result<Json<MemoryKeys>, String> {
        exec_memory_list(&self.store, input)
    }

    #[tool(description = "Delete one entry of the shared global memory by key.")]
    async fn memory_delete(
        &self,
        Parameters(input): Parameters<KeyInput>,
    ) -> Result<Json<MemoryDeleted>, String> {
        exec_memory_delete(&self.store, input)
    }
}

/// A running internal memory server, reachable only on loopback with `token`.
pub(crate) struct InternalMcp {
    pub url: String,
    pub token: String,
    pub task: tokio::task::JoinHandle<std::io::Result<()>>,
}

pub(crate) async fn start(
    store: Store,
    cancel: CancellationToken,
) -> Result<InternalMcp, RunError> {
    let token = random_hex(INTERNAL_TOKEN_BYTES)?;
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await?;
    let url = format!("http://{}/mcp", listener.local_addr()?);

    let server = MemoryServer::new(store);
    let service = StreamableHttpService::new(
        move || Ok(server.clone()),
        Arc::new(NeverSessionManager::default()),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .enforce_origin_validation()
            .with_cancellation_token(cancel.child_token()),
    );
    let router = Router::new()
        .route_service("/mcp", service)
        .layer(from_fn_with_state(
            Arc::<str>::from(hash_secret(&token)),
            require_internal_token,
        ));
    let task = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(cancel.cancelled_owned())
            .await
    });
    Ok(InternalMcp { url, token, task })
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[tokio::test]
    async fn memory_crud_and_prefix_listing() -> TestResult {
        let server = MemoryServer::new(Store::open_in_memory()?);

        let created = server
            .memory_set(Parameters(SetInput {
                key: "beta/1".to_owned(),
                content: "b1".to_owned(),
            }))
            .await?;
        assert_eq!(created.0.sector_id, GLOBAL_SECTOR);
        assert_eq!(created.0.key, "beta/1");
        assert_eq!(created.0.content, "b1");

        server
            .memory_set(Parameters(SetInput {
                key: "alpha/2".to_owned(),
                content: "a2".to_owned(),
            }))
            .await?;
        server
            .memory_set(Parameters(SetInput {
                key: "alpha/1".to_owned(),
                content: "a1".to_owned(),
            }))
            .await?;
        server
            .memory_set(Parameters(SetInput {
                key: "a%literal".to_owned(),
                content: "pct".to_owned(),
            }))
            .await?;

        let got = server
            .memory_get(Parameters(KeyInput {
                key: "alpha/1".to_owned(),
            }))
            .await?;
        assert_eq!(got.0.content, "a1");

        let all = server
            .memory_list(Parameters(ListInput { prefix: None }))
            .await?;
        let all_keys: Vec<&str> = all.0.entries.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(all_keys, ["a%literal", "alpha/1", "alpha/2", "beta/1"]);

        let alpha = server
            .memory_list(Parameters(ListInput {
                prefix: Some("alpha/".to_owned()),
            }))
            .await?;
        let alpha_keys: Vec<&str> = alpha.0.entries.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(alpha_keys, ["alpha/1", "alpha/2"]);

        let literal = server
            .memory_list(Parameters(ListInput {
                prefix: Some("a%".to_owned()),
            }))
            .await?;
        let literal_keys: Vec<&str> = literal.0.entries.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(literal_keys, ["a%literal"]);

        let first_del = server
            .memory_delete(Parameters(KeyInput {
                key: "alpha/1".to_owned(),
            }))
            .await?;
        assert!(first_del.0.deleted);

        let second_del = server
            .memory_delete(Parameters(KeyInput {
                key: "alpha/1".to_owned(),
            }))
            .await?;
        assert!(!second_del.0.deleted);

        let missing = server
            .memory_get(Parameters(KeyInput {
                key: "alpha/1".to_owned(),
            }))
            .await;
        assert!(matches!(
            missing,
            Err(ref msg) if msg == "no memory entry for key alpha/1"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn memory_set_validates_key_length() -> TestResult {
        let server = MemoryServer::new(Store::open_in_memory()?);

        for invalid_key in ["".to_owned(), "   ".to_owned(), "x".repeat(257)] {
            let result = server
                .memory_set(Parameters(SetInput {
                    key: invalid_key,
                    content: "val".to_owned(),
                }))
                .await;
            assert!(matches!(
                result,
                Err(ref msg) if msg == "key must be 1 to 256 characters"
            ));
        }

        let max_key = "k".repeat(256);
        let accepted = server
            .memory_set(Parameters(SetInput {
                key: max_key.clone(),
                content: "ok".to_owned(),
            }))
            .await?;
        assert_eq!(accepted.0.key, max_key);
        Ok(())
    }

    #[tokio::test]
    async fn start_binds_loopback_and_shuts_down_on_cancel() -> TestResult {
        let store = Store::open_in_memory()?;
        let cancel = CancellationToken::new();
        let mcp = start(store, cancel.clone()).await?;

        assert!(mcp.url.starts_with("http://127.0.0.1:"));
        assert!(mcp.url.ends_with("/mcp"));
        assert_eq!(mcp.token.len(), 64);
        assert!(mcp.token.chars().all(|c| c.is_ascii_hexdigit()));

        cancel.cancel();
        mcp.task.await??;
        Ok(())
    }
}
