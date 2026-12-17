//! Public MCP server: `ask_assistant` and direct shared-memory system procedures.

use std::sync::Arc;

use rmcp::handler::server::wrapper::{Json, Parameters};
use rmcp::model::ProgressNotificationParam;
use rmcp::service::RequestContext;
use rmcp::{RoleServer, schemars, tool, tool_router};
use scomp_acp_bridge::{Harness, Turn};
use scomp_storage::{Store, StoreError, random_hex};
use serde::{Deserialize, Serialize};

use crate::mcp::memory::{
    KeyInput, ListInput, MemoryDeleted, MemoryKeys, MemoryRecord, SetInput, exec_memory_delete,
    exec_memory_get, exec_memory_list, exec_memory_set,
};

const CONVERSATION_ID_BYTES: usize = 16;

#[derive(Clone)]
pub(crate) struct AssistantServer {
    harness: Arc<dyn Harness>,
    harness_name: Arc<str>,
    store: Store,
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

#[tool_router(server_handler)]
impl AssistantServer {
    #[tool(
        description = "Ask the user's personal assistant an open question. The assistant uses its own skills, sub-agents and memory. Pass the returned conversation_id to continue the same conversation."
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

#[cfg(test)]
mod tests {
    use scomp_acp_bridge::{BoxFuture, HarnessError, Progress, TurnOutcome};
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
}
