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
struct KeyInput {
    /// Memory key.
    key: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct SetInput {
    /// Memory key, 1 to 256 characters.
    key: String,
    /// Content stored under the key.
    content: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct ListInput {
    /// Only keys starting with this prefix are listed.
    prefix: Option<String>,
}

#[derive(Serialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct MemoryRecord {
    sector_id: String,
    key: String,
    content: String,
    created_at: String,
    updated_at: String,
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
struct MemoryKey {
    key: String,
    updated_at: String,
}

#[derive(Serialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct MemoryKeys {
    entries: Vec<MemoryKey>,
}

#[derive(Serialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct MemoryDeleted {
    deleted: bool,
}

fn storage_error(error: StoreError) -> String {
    format!("storage error: {error}")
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
        self.store
            .memory_get(GLOBAL_SECTOR, &input.key)
            .map_err(storage_error)?
            .map(|entry| Json(entry.into()))
            .ok_or_else(|| format!("no memory entry for key {}", input.key))
    }

    #[tool(description = "Create or update one entry of the shared global memory.")]
    async fn memory_set(
        &self,
        Parameters(input): Parameters<SetInput>,
    ) -> Result<Json<MemoryRecord>, String> {
        let key_length = input.key.trim().chars().count();
        if key_length == 0 || input.key.chars().count() > MAX_KEY_CHARS {
            return Err(format!("key must be 1 to {MAX_KEY_CHARS} characters"));
        }
        self.store
            .memory_set(GLOBAL_SECTOR, &input.key, &input.content)
            .map(|entry| Json(entry.into()))
            .map_err(storage_error)
    }

    #[tool(description = "List the keys of the shared global memory, optionally by prefix.")]
    async fn memory_list(
        &self,
        Parameters(input): Parameters<ListInput>,
    ) -> Result<Json<MemoryKeys>, String> {
        let entries = self
            .store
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

    #[tool(description = "Delete one entry of the shared global memory by key.")]
    async fn memory_delete(
        &self,
        Parameters(input): Parameters<KeyInput>,
    ) -> Result<Json<MemoryDeleted>, String> {
        self.store
            .memory_delete(GLOBAL_SECTOR, &input.key)
            .map(|deleted| Json(MemoryDeleted { deleted }))
            .map_err(storage_error)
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
