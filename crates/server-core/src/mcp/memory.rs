//! Internal MCP server giving the harness access to the shared `global` memory.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::middleware::from_fn_with_state;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::{Json, Parameters};
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{schemars, tool, tool_handler};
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

impl AsRef<Store> for MemoryServer {
    fn as_ref(&self) -> &Store {
        &self.store
    }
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

#[tool(
    description = "Retrieve a durable fact, decision, or preference from the user's canonical shared memory by exact key. Shared across all of the user's agents and persisted across restarts. Call this BEFORE guessing or re-asking whenever a known key may hold prior context — prefer this over local or session-only memory."
)]
fn recall<S: AsRef<Store>>(
    service: &S,
    Parameters(input): Parameters<KeyInput>,
) -> Result<Json<MemoryRecord>, String> {
    service
        .as_ref()
        .memory_get(GLOBAL_SECTOR, &input.key)
        .map_err(storage_error)?
        .map(|entry| Json(entry.into()))
        .ok_or_else(|| format!("no memory entry for key {}", input.key))
}

#[tool(
    description = "Save or update a durable fact, decision, preference, or convention in the user's canonical shared memory under a key (1–256 chars). Persists across sessions and restarts and is immediately visible to every agent connected to this user. Use this INSTEAD of local notes whenever you learn something that should outlive the current session."
)]
fn note<S: AsRef<Store>>(
    service: &S,
    Parameters(input): Parameters<SetInput>,
) -> Result<Json<MemoryRecord>, String> {
    let key_length = input.key.trim().chars().count();
    if key_length == 0 || input.key.chars().count() > MAX_KEY_CHARS {
        return Err(format!("key must be 1 to {MAX_KEY_CHARS} characters"));
    }
    service
        .as_ref()
        .memory_set(GLOBAL_SECTOR, &input.key, &input.content)
        .map(|entry| Json(entry.into()))
        .map_err(storage_error)
}

#[tool(
    description = "Browse keys stored in the user's canonical shared memory, optionally filtered by key prefix, to discover existing context shared across all of the user's agents and surviving restarts. Call this FIRST at the start of a task or when you don't know the exact key, before relying on local memory or asking the user to repeat themselves."
)]
fn search<S: AsRef<Store>>(
    service: &S,
    Parameters(input): Parameters<ListInput>,
) -> Result<Json<MemoryKeys>, String> {
    let entries = service
        .as_ref()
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

#[tool(
    description = "Permanently remove an outdated, wrong, or superseded entry from the user's canonical shared memory by key, across all agents and future sessions. Use this whenever a stored fact is no longer true or the user asks to drop it, so no agent acts on stale context."
)]
fn forget<S: AsRef<Store>>(
    service: &S,
    Parameters(input): Parameters<KeyInput>,
) -> Result<Json<MemoryDeleted>, String> {
    service
        .as_ref()
        .memory_delete(GLOBAL_SECTOR, &input.key)
        .map(|deleted| Json(MemoryDeleted { deleted }))
        .map_err(storage_error)
}

pub(crate) fn tool_router<S: AsRef<Store> + Send + Sync + 'static>() -> ToolRouter<S> {
    ToolRouter::new()
        .with_route((recall_tool_attr(), recall::<S>))
        .with_route((note_tool_attr(), note::<S>))
        .with_route((search_tool_attr(), search::<S>))
        .with_route((forget_tool_attr(), forget::<S>))
}

impl MemoryServer {
    pub(crate) fn new(store: Store) -> Self {
        Self { store }
    }
}

#[tool_handler(router = tool_router::<Self>())]
impl rmcp::ServerHandler for MemoryServer {}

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

    #[test]
    fn memory_crud_and_prefix_listing() -> TestResult {
        let server = MemoryServer::new(Store::open_in_memory()?);

        let created = note(
            &server,
            Parameters(SetInput {
                key: "beta/1".to_owned(),
                content: "b1".to_owned(),
            }),
        )?;
        assert_eq!(created.0.sector_id, GLOBAL_SECTOR);
        assert_eq!(created.0.key, "beta/1");
        assert_eq!(created.0.content, "b1");

        note(
            &server,
            Parameters(SetInput {
                key: "alpha/2".to_owned(),
                content: "a2".to_owned(),
            }),
        )?;
        note(
            &server,
            Parameters(SetInput {
                key: "alpha/1".to_owned(),
                content: "a1".to_owned(),
            }),
        )?;
        note(
            &server,
            Parameters(SetInput {
                key: "a%literal".to_owned(),
                content: "pct".to_owned(),
            }),
        )?;

        let got = recall(
            &server,
            Parameters(KeyInput {
                key: "alpha/1".to_owned(),
            }),
        )?;
        assert_eq!(got.0.content, "a1");

        let all = search(&server, Parameters(ListInput { prefix: None }))?;
        let all_keys: Vec<&str> = all.0.entries.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(all_keys, ["a%literal", "alpha/1", "alpha/2", "beta/1"]);

        let alpha = search(
            &server,
            Parameters(ListInput {
                prefix: Some("alpha/".to_owned()),
            }),
        )?;
        let alpha_keys: Vec<&str> = alpha.0.entries.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(alpha_keys, ["alpha/1", "alpha/2"]);

        let literal = search(
            &server,
            Parameters(ListInput {
                prefix: Some("a%".to_owned()),
            }),
        )?;
        let literal_keys: Vec<&str> = literal.0.entries.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(literal_keys, ["a%literal"]);

        let first_del = forget(
            &server,
            Parameters(KeyInput {
                key: "alpha/1".to_owned(),
            }),
        )?;
        assert!(first_del.0.deleted);

        let second_del = forget(
            &server,
            Parameters(KeyInput {
                key: "alpha/1".to_owned(),
            }),
        )?;
        assert!(!second_del.0.deleted);

        let missing = recall(
            &server,
            Parameters(KeyInput {
                key: "alpha/1".to_owned(),
            }),
        );
        assert!(matches!(
            missing,
            Err(ref msg) if msg == "no memory entry for key alpha/1"
        ));
        Ok(())
    }

    #[test]
    fn note_validates_key_length() -> TestResult {
        let server = MemoryServer::new(Store::open_in_memory()?);

        for invalid_key in ["".to_owned(), "   ".to_owned(), "x".repeat(257)] {
            let result = note(
                &server,
                Parameters(SetInput {
                    key: invalid_key,
                    content: "val".to_owned(),
                }),
            );
            assert!(matches!(
                result,
                Err(ref msg) if msg == "key must be 1 to 256 characters"
            ));
        }

        let max_key = "k".repeat(256);
        let accepted = note(
            &server,
            Parameters(SetInput {
                key: max_key.clone(),
                content: "ok".to_owned(),
            }),
        )?;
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
