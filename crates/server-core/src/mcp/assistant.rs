//! Public MCP server: `ask_assistant`, `clarify`, `guide`, and `ship`, plus direct shared-memory system procedures.

use std::sync::Arc;

use rmcp::ErrorData as McpError;
use rmcp::handler::server::tool::{ToolCallContext, ToolRouter, parse_json_object};
use rmcp::handler::server::wrapper::{Json, Parameters};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams, ClientCapabilities,
    ContentBlock, CreateTaskResult, GetTaskParams, GetTaskResult, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool, UpdateTaskParams,
};
use rmcp::service::RequestContext;
use rmcp::task_manager::{TaskContext, TaskExit, TaskManager, TaskOptions};
use rmcp::{RoleServer, schemars, tool, tool_router};
use scomp_acp_bridge::{Harness, Turn};
use scomp_storage::{Store, StoreError, random_hex};
use serde::{Deserialize, Serialize};

use crate::config::TasksConfig;
use crate::mcp::memory::build_context_snapshot;

const CONVERSATION_ID_BYTES: usize = 16;
const TASK_POLL_INTERVAL_MS: u64 = 250;

const WORKFLOW_GUIDE: &str = "Start a session by calling guide (or search/recall) to load the global workflow, user context, and canonical memory keys. Memory convention: use lowercase <scope>.<name> snake_case keys (e.g. identity.*, preferences.*, project.*, workflow.*) and call search before creating a key with note; use forget to remove stale entries. Tool routing: use ask_assistant for technical questions, code inspection, debugging, or operations; use clarify to frame a new feature, refactor, or bug fix before editing code and stop for user validation; use ship only after explicit user validation or go-ahead, passing the clarify conversation_id when available. Do not interrogate the user just to fill missing memory keys.";

#[derive(Clone)]
pub(crate) struct AssistantServer {
    harness: Arc<dyn Harness>,
    harness_name: Arc<str>,
    store: Store,
    router: ToolRouter<Self>,
    tasks: TaskManager,
    tasks_config: TasksConfig,
    effective_turn_timeout_secs: u64,
}

impl AsRef<Store> for AssistantServer {
    fn as_ref(&self) -> &Store {
        &self.store
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct AskAssistantInput {
    /// The request text sent to the harness as one text block; `clarify`/`ship` prepend their slash command before forwarding.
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

#[derive(Serialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct GuideOutput {
    workflow_guide: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    user_context: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    memory_hints: Option<String>,
}

fn storage_error(error: StoreError) -> String {
    format!("storage error: {error}")
}

/// Builds the exact prompt text sent to the harness as a single text block: `ask_assistant`
/// forwards the question unchanged, while `clarify`/`ship` prepend their slash command followed
/// by one ASCII space, with the question kept verbatim.
fn dispatch_prompt(slash_command: Option<&str>, question: &str) -> String {
    match slash_command {
        Some(cmd) => format!("{cmd} {question}"),
        None => question.to_owned(),
    }
}

impl AssistantServer {
    pub(crate) fn new(
        harness: Arc<dyn Harness>,
        harness_name: Arc<str>,
        store: Store,
        tasks_config: TasksConfig,
        effective_turn_timeout_secs: u64,
    ) -> Self {
        Self {
            harness,
            harness_name,
            store,
            router: Self::tool_router() + crate::mcp::memory::tool_router(),
            tasks: TaskManager::new(),
            tasks_config,
            effective_turn_timeout_secs,
        }
    }

    pub(crate) fn task_manager(&self) -> TaskManager {
        self.tasks.clone()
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

    /// Validates input and spawns an asynchronous SEP-2663 task for `ask_assistant`,
    /// `clarify`, or `ship`.
    fn handle_task_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
        tool_name: &str,
        slash_command: Option<&'static str>,
    ) -> Result<CallToolResponse, McpError> {
        let client_supports_tasks = context
            .client_capabilities()
            .is_some_and(|caps| caps.supports_tasks());
        if !client_supports_tasks {
            return Err(McpError::missing_required_client_capability(
                ClientCapabilities::builder().enable_tasks().build(),
            ));
        }

        let input: AskAssistantInput =
            match parse_json_object(request.arguments.unwrap_or_default()) {
                Ok(input) => input,
                Err(err) => {
                    return Ok(CallToolResponse::Complete(CallToolResult::error(vec![
                        ContentBlock::text(err.message),
                    ])));
                }
            };

        if input.question.trim().is_empty() {
            return Ok(CallToolResponse::Complete(CallToolResult::error(vec![
                ContentBlock::text("question must not be empty"),
            ])));
        }
        let session_id = match input
            .conversation_id
            .as_deref()
            .map(|id| self.resolve_session(id))
            .transpose()
        {
            Ok(session_id) => session_id,
            Err(msg) => {
                return Ok(CallToolResponse::Complete(CallToolResult::error(vec![
                    ContentBlock::text(msg),
                ])));
            }
        };

        let ttl_ms = u64::try_from(
            self.tasks_config
                .ttl_for_tool(tool_name, self.effective_turn_timeout_secs)
                .as_millis(),
        )
        .unwrap_or(u64::MAX);
        let options = TaskOptions::new()
            .with_ttl_ms(ttl_ms)
            .with_poll_interval_ms(TASK_POLL_INTERVAL_MS)
            .with_status_message("working");

        let harness = Arc::clone(&self.harness);
        let harness_name = Arc::clone(&self.harness_name);
        let store = self.store.clone();
        let task = self.tasks.spawn(options, move |task_ctx| {
            Box::pin(execute_turn_task(
                harness,
                harness_name,
                store,
                input,
                session_id,
                slash_command,
                task_ctx,
            ))
        });
        Ok(CallToolResponse::Task(CreateTaskResult::new(task)))
    }
}

/// Shared turn execution backing `ask_assistant`, `clarify`, and `ship` MCP tasks:
/// forwards ACP progress into `statusMessage`, observes cooperative cancellation via
/// `task_ctx.cancelled()`, and records conversation continuity on success.
async fn execute_turn_task(
    harness: Arc<dyn Harness>,
    harness_name: Arc<str>,
    store: Store,
    input: AskAssistantInput,
    session_id: Option<String>,
    slash_command: Option<&'static str>,
    task_ctx: TaskContext,
) -> Result<CallToolResult, TaskExit> {
    let (progress_sender, mut progress_receiver) = tokio::sync::mpsc::unbounded_channel();
    let turn = Turn {
        session_id,
        question: dispatch_prompt(slash_command, &input.question),
    };
    let ask = harness.ask(turn, progress_sender);
    let forward = async {
        while let Some(progress) = progress_receiver.recv().await {
            task_ctx.set_status_message(progress.label());
        }
    };
    let outcome = tokio::select! {
        (outcome, ()) = async { tokio::join!(ask, forward) } => outcome,
        () = task_ctx.cancelled() => return Err(TaskExit::Cancelled),
    };
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(error) => {
            return Ok(CallToolResult::error(vec![ContentBlock::text(
                error.to_string(),
            )]));
        }
    };

    let conversation_id = match input.conversation_id {
        Some(id) => {
            if let Err(err) = store.conversation_touch(&id) {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    storage_error(err),
                )]));
            }
            id
        }
        None => {
            let id = match random_hex(CONVERSATION_ID_BYTES) {
                Ok(id) => id,
                Err(err) => {
                    return Ok(CallToolResult::error(vec![ContentBlock::text(
                        storage_error(err),
                    )]));
                }
            };
            if let Err(err) = store.conversation_insert(&id, &harness_name, &outcome.session_id) {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    storage_error(err),
                )]));
            }
            id
        }
    };

    let value = serde_json::to_value(AskAssistantOutput {
        answer: outcome.answer,
        conversation_id,
    })
    .map_err(|error| {
        TaskExit::Error(McpError::internal_error(
            format!("failed to serialize tool output: {error}"),
            None,
        ))
    })?;
    Ok(CallToolResult::structured(value))
}

#[tool_router]
impl AssistantServer {
    #[tool(
        description = "Ask the user's technical coding and operations assistant for repository questions, code inspection, debugging help, architecture discussions, or system operations. Call this in priority whenever the user asks about a personal project, code, a repository, or system operations outside a formal build workflow. For framing a new feature, refactor, or bug fix, call clarify first; for end-to-end implementation after approval, call ship. Do not use for general web or deep research. Pass the returned conversation_id to continue the same conversation."
    )]
    fn ask_assistant(
        &self,
        Parameters(_input): Parameters<AskAssistantInput>,
    ) -> Result<Json<AskAssistantOutput>, String> {
        Err("tool must be invoked via task-capable call_tool dispatch".to_owned())
    }

    #[tool(
        description = "Frame and refine a new feature, task, refactor, or bug fix before planning or coding. Runs parallel read-only exploration across the codebase, dependencies, docs, and project memory first instead of guessing or interrogating the user, then produces a single structured alignment brief (Goal, Scope, Approach, Validation, Decisions, Hypotheses, and minimal Open questions) and stops for user validation without modifying files or branches. Call this in priority whenever the user introduces a coding change to build or wants to clarify scope before implementation; pass the returned conversation_id to iterate on the brief, then hand off to ship once the user validates it."
    )]
    fn clarify(
        &self,
        Parameters(_input): Parameters<AskAssistantInput>,
    ) -> Result<Json<AskAssistantOutput>, String> {
        Err("tool must be invoked via task-capable call_tool dispatch".to_owned())
    }

    #[tool(
        description = "Return the global workflow guide for using these tools together, plus a compact user context sentence and hints for missing canonical memory keys. Call this FIRST at the start of a new session before invoking other tools. Read-only; never modifies files or memory."
    )]
    fn guide(&self) -> Result<Json<GuideOutput>, String> {
        let snapshot = build_context_snapshot(&self.store).map_err(storage_error)?;
        Ok(Json(GuideOutput {
            workflow_guide: WORKFLOW_GUIDE,
            user_context: snapshot.user_context,
            memory_hints: snapshot.memory_hints,
        }))
    }

    #[tool(
        description = "Execute a validated clarify brief or explicitly approved coding task end-to-end without intermediate approval gates. Automatically creates a dedicated feature branch from develop (leaving develop and main untouched) and runs a full autonomous delivery pipeline: technical specification with strict file whitelists, parallel implementation waves, independent code review and fix cycles, automated local validation (lint, tests, build), and a final brief-alignment audit, returning a concise report ready for a PR. Call this in priority once the user validates a brief or gives explicit go-ahead to implement, passing the clarify conversation_id when available; if the scope is not yet framed or approved, call clarify first."
    )]
    fn ship(
        &self,
        Parameters(_input): Parameters<AskAssistantInput>,
    ) -> Result<Json<AskAssistantOutput>, String> {
        Err("tool must be invoked via task-capable call_tool dispatch".to_owned())
    }
}

impl rmcp::ServerHandler for AssistantServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tasks()
                .build(),
        )
        .with_instructions(WORKFLOW_GUIDE)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(ListToolsResult::with_all_items(self.router.list_all()))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.router.get(name).cloned()
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        match request.name.as_ref() {
            "ask_assistant" => self.handle_task_tool(request, context, "ask_assistant", None),
            "clarify" => self.handle_task_tool(request, context, "clarify", Some("/clarify")),
            "ship" => self.handle_task_tool(request, context, "ship", Some("/ship")),
            _ => {
                self.router
                    .call(ToolCallContext::new(self, request, context))
                    .await
            }
        }
    }

    async fn get_task(
        &self,
        request: GetTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, McpError> {
        Ok(GetTaskResult::new(self.tasks.get_task(&request.task_id)?))
    }

    async fn update_task(
        &self,
        request: UpdateTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        self.tasks
            .update_task(&request.task_id, request.input_responses)
    }

    async fn cancel_task(
        &self,
        request: CancelTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        self.tasks.cancel_task(&request.task_id)
    }
}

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
        AssistantServer::new(
            Arc::new(DummyHarness),
            Arc::from(harness_name),
            store,
            TasksConfig::default(),
            600,
        )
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
            [
                "ask_assistant",
                "clarify",
                "forget",
                "guide",
                "note",
                "recall",
                "search",
                "ship"
            ]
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
                        "Ask the user's technical coding and operations assistant for repository questions, code inspection, debugging help, architecture discussions, or system operations. Call this in priority whenever the user asks about a personal project, code, a repository, or system operations outside a formal build workflow. For framing a new feature, refactor, or bug fix, call clarify first; for end-to-end implementation after approval, call ship. Do not use for general web or deep research. Pass the returned conversation_id to continue the same conversation."
                    )
                ),
                (
                    "clarify",
                    Some(
                        "Frame and refine a new feature, task, refactor, or bug fix before planning or coding. Runs parallel read-only exploration across the codebase, dependencies, docs, and project memory first instead of guessing or interrogating the user, then produces a single structured alignment brief (Goal, Scope, Approach, Validation, Decisions, Hypotheses, and minimal Open questions) and stops for user validation without modifying files or branches. Call this in priority whenever the user introduces a coding change to build or wants to clarify scope before implementation; pass the returned conversation_id to iterate on the brief, then hand off to ship once the user validates it."
                    )
                ),
                (
                    "forget",
                    Some(
                        "Permanently remove an outdated, wrong, or superseded entry from the user's canonical shared memory by key, across all agents and future sessions. Use this whenever a stored fact is no longer true or the user asks to drop it, so no agent acts on stale context."
                    )
                ),
                (
                    "guide",
                    Some(
                        "Return the global workflow guide for using these tools together, plus a compact user context sentence and hints for missing canonical memory keys. Call this FIRST at the start of a new session before invoking other tools. Read-only; never modifies files or memory."
                    )
                ),
                (
                    "note",
                    Some(
                        "Save or update a durable fact, decision, preference, or convention in the user's canonical shared memory under a key (1–256 chars). Persists across sessions and restarts and is immediately visible to every agent connected to this user. Use this INSTEAD of local notes whenever you learn something that should outlive the current session. Prefer lowercase <scope>.<name> snake_case keys (e.g. identity.*, preferences.*, project.*, workflow.*), and call search first to reuse an existing key before inventing a new one. Canonical context keys: identity.assistant_name, identity.user_name, preferences.language, preferences.style."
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
                (
                    "ship",
                    Some(
                        "Execute a validated clarify brief or explicitly approved coding task end-to-end without intermediate approval gates. Automatically creates a dedicated feature branch from develop (leaving develop and main untouched) and runs a full autonomous delivery pipeline: technical specification with strict file whitelists, parallel implementation waves, independent code review and fix cycles, automated local validation (lint, tests, build), and a final brief-alignment audit, returning a concise report ready for a PR. Call this in priority once the user validates a brief or gives explicit go-ahead to implement, passing the clarify conversation_id when available; if the scope is not yet framed or approved, call clarify first."
                    )
                ),
            ]
        );
    }

    #[test]
    fn dispatch_prompt_constructs_exact_prompt_text() {
        assert_eq!(dispatch_prompt(None, "hello"), "hello");
        assert_eq!(
            dispatch_prompt(Some("/clarify"), "frame the auth refactor"),
            "/clarify frame the auth refactor"
        );
        assert_eq!(
            dispatch_prompt(Some("/ship"), "implement it"),
            "/ship implement it"
        );
        // Leading/trailing spaces are preserved verbatim after the single separator space.
        assert_eq!(
            dispatch_prompt(Some("/clarify"), "  padded question  "),
            "/clarify   padded question  "
        );
        assert_eq!(dispatch_prompt(None, "  keep me  "), "  keep me  ");
    }

    #[test]
    fn server_info_advertises_tools_tasks_and_workflow_guide() -> TestResult {
        use rmcp::ServerHandler;

        let server = test_server(Store::open_in_memory()?, "omp");
        let info = server.get_info();
        assert!(info.capabilities.tools.is_some());
        assert!(info.capabilities.supports_tasks());
        assert_eq!(info.instructions.as_deref(), Some(WORKFLOW_GUIDE));
        Ok(())
    }

    #[test]
    fn guide_returns_workflow_context_and_missing_hints() -> TestResult {
        let store = Store::open_in_memory()?;
        let server = test_server(store.clone(), "omp");

        let empty = server.guide()?;
        assert_eq!(empty.0.workflow_guide, WORKFLOW_GUIDE);
        assert_eq!(empty.0.user_context, None);
        assert_eq!(
            empty.0.memory_hints.as_deref(),
            Some(
                "If the user mentions these details, store them with note using: identity.assistant_name (assistant name), identity.user_name (user name), preferences.language (preferred language), preferences.style (tone or style). Do not ask proactively just to fill them."
            )
        );

        store.memory_set(
            scomp_storage::GLOBAL_SECTOR,
            "identity.assistant_name",
            "Friday (American pronunciation)",
        )?;
        store.memory_set(
            scomp_storage::GLOBAL_SECTOR,
            "identity.user_name",
            "Michaël",
        )?;

        let partial = server.guide()?;
        assert_eq!(
            partial.0.user_context.as_deref(),
            Some(
                "Respond as \"Friday (American pronunciation)\" and address the user as \"Michaël\"."
            )
        );
        assert_eq!(
            partial.0.memory_hints.as_deref(),
            Some(
                "If the user mentions these details, store them with note using: preferences.language (preferred language), preferences.style (tone or style). Do not ask proactively just to fill them."
            )
        );

        store.memory_set(
            scomp_storage::GLOBAL_SECTOR,
            "preferences.language",
            "French",
        )?;
        store.memory_set(scomp_storage::GLOBAL_SECTOR, "preferences.style", "concise")?;

        let full = server.guide()?;
        assert_eq!(
            full.0.user_context.as_deref(),
            Some(
                "Respond as \"Friday (American pronunciation)\", address the user as \"Michaël\", respond in \"French\", and follow style \"concise\"."
            )
        );
        assert_eq!(full.0.memory_hints, None);
        Ok(())
    }
}
