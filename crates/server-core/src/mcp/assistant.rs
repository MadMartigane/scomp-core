//! Public MCP server: `ask_assistant` and direct shared-memory system procedures.

use std::sync::Arc;

use rmcp::handler::server::wrapper::{Json, Parameters};
use rmcp::model::ProgressNotificationParam;
use rmcp::service::RequestContext;
use rmcp::{RoleServer, schemars, tool, tool_handler, tool_router};
use scomp_acp_bridge::{Harness, Turn};
use scomp_storage::{Store, StoreError, random_hex};
use serde::{Deserialize, Serialize};

const CONVERSATION_ID_BYTES: usize = 16;

#[derive(Clone)]
pub(crate) struct AssistantServer {
    harness: Arc<dyn Harness>,
    harness_name: Arc<str>,
    store: Store,
}

impl AsRef<Store> for AssistantServer {
    fn as_ref(&self) -> &Store {
        &self.store
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct AskAssistantInput {
    /// The question, forwarded unchanged to the assistant.
    question: String,
    /// Conversation to continue; omit to start a new one.
    #[serde(default)]
    conversation_id: Option<String>,
}

#[derive(Serialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct AskAssistantOutput {
    answer: String,
    conversation_id: String,
}

fn storage_error(error: StoreError) -> String {
    format!("storage error: {error}")
}

impl AssistantServer {
    pub(crate) fn new(harness: Arc<dyn Harness>, harness_name: Arc<str>, store: Store) -> Self {
        Self {
            harness,
            harness_name,
            store,
        }
    }

    /// The harness session to continue, or `None` for a new conversation.
    fn resolve_session(&self, conversation_id: &str) -> Result<String, String> {
        let conversation = self
            .store
            .conversation_get(conversation_id)
            .map_err(storage_error)?
            .ok_or_else(|| format!("unknown conversation_id: {conversation_id}"))?;
        if *conversation.harness != *self.harness_name {
            return Err(format!(
                "conversation {conversation_id} belongs to harness {}, but the active harness is {}",
                conversation.harness, self.harness_name
            ));
        }
        Ok(conversation.session_id)
    }
}

#[tool_router]
impl AssistantServer {
    #[tool(
        description = "Ask the user's technical coding and operations assistant. Call this in priority whenever the user mentions a personal project, code, a repository, debugging, architecture, or system operations. Do not use for general web or deep research. Pass the returned conversation_id to continue the same conversation."
    )]
    async fn ask_assistant(
        &self,
        Parameters(input): Parameters<AskAssistantInput>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<Json<AskAssistantOutput>, String> {
        if input.question.trim().is_empty() {
            return Err("question must not be empty".to_owned());
        }
        let session_id = input
            .conversation_id
            .as_deref()
            .map(|id| self.resolve_session(id))
            .transpose()?;

        let (progress_sender, mut progress_receiver) = tokio::sync::mpsc::unbounded_channel();
        let turn = Turn {
            session_id,
            question: input.question,
        };
        let ask = self.harness.ask(turn, progress_sender);
        let forward = async {
            let progress_token = ctx.meta.get_progress_token();
            let mut count = 0_u32;
            while let Some(progress) = progress_receiver.recv().await {
                count = count.saturating_add(1);
                if let Some(token) = &progress_token {
                    let param = ProgressNotificationParam::new(token.clone(), f64::from(count))
                        .with_message(progress.label());
                    // A client that stopped listening must not fail the turn.
                    let _ = ctx.peer.notify_progress(param).await;
                }
            }
        };
        let (outcome, ()) = tokio::join!(ask, forward);
        let outcome = outcome.map_err(|error| error.to_string())?;

        let conversation_id = match input.conversation_id {
            Some(id) => {
                self.store.conversation_touch(&id).map_err(storage_error)?;
                id
            }
            None => {
                let id = random_hex(CONVERSATION_ID_BYTES).map_err(storage_error)?;
                self.store
                    .conversation_insert(&id, &self.harness_name, &outcome.session_id)
                    .map_err(storage_error)?;
                id
            }
        };
        Ok(Json(AskAssistantOutput {
            answer: outcome.answer,
            conversation_id,
        }))
    }
}

#[tool_handler(router = (Self::tool_router() + crate::mcp::memory::tool_router()))]
impl rmcp::ServerHandler for AssistantServer {}

#[cfg(test)]
mod tests {
    use scomp_acp_bridge::{BoxFuture, HarnessError, LoadedSession, Progress, TurnOutcome};
    use tokio::sync::mpsc::UnboundedSender;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    struct DummyHarness;

    impl Harness for DummyHarness {
        fn ask<'a>(
            &'a self,
            _turn: Turn,
            _progress: UnboundedSender<Progress>,
        ) -> BoxFuture<'a, Result<TurnOutcome, HarnessError>> {
            Box::pin(async { Err(HarnessError::Refused) })
        }

        fn load_session<'a>(
            &'a self,
            _session_id: String,
        ) -> BoxFuture<'a, Result<LoadedSession, HarnessError>> {
            Box::pin(async { Err(HarnessError::LoadUnsupported) })
        }

        fn shutdown(&self) -> BoxFuture<'_, ()> {
            Box::pin(async {})
        }
    }

    fn test_server(store: Store, harness_name: &str) -> AssistantServer {
        AssistantServer::new(Arc::new(DummyHarness), Arc::from(harness_name), store)
    }

    #[test]
    fn resolve_session_rejects_unknown_conversation_id() -> TestResult {
        let server = test_server(Store::open_in_memory()?, "omp");
        assert_eq!(
            server.resolve_session("missing"),
            Err("unknown conversation_id: missing".to_owned())
        );
        Ok(())
    }

    #[test]
    fn resolve_session_rejects_mismatched_harness() -> TestResult {
        let store = Store::open_in_memory()?;
        store.conversation_insert("c1", "agy", "acp-sess-1")?;
        let server = test_server(store, "omp");

        assert_eq!(
            server.resolve_session("c1"),
            Err("conversation c1 belongs to harness agy, but the active harness is omp".to_owned())
        );
        Ok(())
    }

    #[test]
    fn resolve_session_returns_session_id_for_matching_harness() -> TestResult {
        let store = Store::open_in_memory()?;
        store.conversation_insert("c1", "omp", "acp-sess-1")?;
        let server = test_server(store, "omp");

        assert_eq!(server.resolve_session("c1"), Ok("acp-sess-1".to_owned()));
        Ok(())
    }

    #[test]
    fn assistant_router_exposes_expected_tools_and_verbatim_descriptions() {
        let router = AssistantServer::tool_router() + crate::mcp::memory::tool_router();
        let mut tools = router.list_all();
        tools.sort_by(|a, b| a.name.cmp(&b.name));

        let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
        assert_eq!(
            names,
            ["ask_assistant", "forget", "note", "recall", "search"]
        );

        let descriptions: Vec<(&str, Option<&str>)> = tools
            .iter()
            .map(|t| (t.name.as_ref(), t.description.as_deref()))
            .collect();
        assert_eq!(
            descriptions,
            [
                (
                    "ask_assistant",
                    Some(
                        "Ask the user's technical coding and operations assistant. Call this in priority whenever the user mentions a personal project, code, a repository, debugging, architecture, or system operations. Do not use for general web or deep research. Pass the returned conversation_id to continue the same conversation."
                    )
                ),
                (
                    "forget",
                    Some(
                        "Permanently remove an outdated, wrong, or superseded entry from the user's canonical shared memory by key, across all agents and future sessions. Use this whenever a stored fact is no longer true or the user asks to drop it, so no agent acts on stale context."
                    )
                ),
                (
                    "note",
                    Some(
                        "Save or update a durable fact, decision, preference, or convention in the user's canonical shared memory under a key (1–256 chars). Persists across sessions and restarts and is immediately visible to every agent connected to this user. Use this INSTEAD of local notes whenever you learn something that should outlive the current session."
                    )
                ),
                (
                    "recall",
                    Some(
                        "Retrieve a durable fact, decision, or preference from the user's canonical shared memory by exact key. Shared across all of the user's agents and persisted across restarts. Call this BEFORE guessing or re-asking whenever a known key may hold prior context — prefer this over local or session-only memory."
                    )
                ),
                (
                    "search",
                    Some(
                        "Browse keys stored in the user's canonical shared memory, optionally filtered by key prefix, to discover existing context shared across all of the user's agents and surviving restarts. Call this FIRST at the start of a task or when you don't know the exact key, before relying on local memory or asking the user to repeat themselves."
                    )
                ),
            ]
        );
    }
}
