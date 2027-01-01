//! Public MCP server: `guide` and async task tools (`task_create`, `task_get`, `task_cancel`,
//! `task_list`), plus direct shared-memory system procedures.

use std::sync::Arc;

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::{Json, Parameters};
use rmcp::model::{ServerCapabilities, ServerConfig};
use rmcp::{schemars, tool, tool_handler, tool_router};
use scomp_acp_bridge::{Harness, Turn};
use scomp_storage::{Store, StoreError, TaskTypeRecord, random_hex};
use serde::{Deserialize, Serialize};

use crate::mcp::memory::build_context_snapshot;
use crate::mcp::tasks::{TaskCancelled, TaskCreated, TaskRegistry, TaskSnapshot, TaskSummary};

const CONVERSATION_ID_BYTES: usize = 16;

const WORKFLOW_GUIDE: &str = "Start a session by calling guide (or search/recall) to load the global workflow, available task types, user context, and canonical memory keys. Prefer scomp-core tools first: when a need falls within scomp-core's scope (enabled task kinds via task_create, or shared memory via recall/note/search/forget), use these before any other tool. Memory convention: use lowercase <scope>.<name> snake_case keys (e.g. identity.*, preferences.*, project.*, workflow.*) and call search before creating a key with note; use forget to remove stale entries. Async task workflow: call task_create with an enabled kind from guide (e.g. ask, clarify, ship, or operator-defined kinds), question, and optional conversation_id; poll task_get with task_id until status is completed, failed, or cancelled; call task_cancel to stop an active task; call task_list to discover active or retained tasks. Memory tools (recall, note, search, forget) execute synchronously. Do not interrogate the user just to fill missing memory keys.";

#[derive(Clone)]
pub(crate) struct AssistantServer {
    harness: Arc<dyn Harness>,
    harness_name: Arc<str>,
    store: Store,
    tasks: TaskRegistry,
    router: ToolRouter<Self>,
}

impl AsRef<Store> for AssistantServer {
    fn as_ref(&self) -> &Store {
        &self.store
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct TaskCreateInput {
    /// Enabled task type name from `guide` (for example `ask`, `clarify`, `ship`, or an operator-defined kind).
    kind: String,
    /// The request text sent to the harness as one text block; slash-command task types prepend their command before forwarding.
    question: String,
    /// Conversation to continue; omit to start a new one.
    #[serde(default)]
    conversation_id: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct TaskIdInput {
    /// Opaque task identifier returned by `task_create`.
    task_id: String,
}

#[derive(Serialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct TaskListOutput {
    tasks: Vec<TaskSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct GuideTaskType {
    name: String,
    description: String,
    usage: String,
}

#[derive(Serialize, schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct GuideOutput {
    workflow_guide: &'static str,
    task_types: Vec<GuideTaskType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    user_context: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    memory_hints: Option<String>,
}

fn storage_error(error: StoreError) -> String {
    format!("storage error: {error}")
}

/// Builds the exact prompt text sent to the harness as a single text block: task types with no
/// slash command forward the question unchanged, while slash-command task types prepend their
/// command followed by one ASCII space, keeping the question verbatim.
fn dispatch_prompt(acp_command: Option<&str>, question: &str) -> String {
    match acp_command {
        Some(cmd) => format!("{cmd} {question}"),
        None => question.to_owned(),
    }
}

fn kind_description(enabled: &[TaskTypeRecord]) -> String {
    if enabled.is_empty() {
        return "Enabled task type name from `guide`. No task types are currently enabled."
            .to_owned();
    }
    let names: Vec<&str> = enabled.iter().map(|t| t.name.as_str()).collect();
    format!(
        "Enabled task type name from `guide`. Currently enabled: {}.",
        names.join(", ")
    )
}

fn enrich_task_create_tool(tool: &mut rmcp::model::Tool, enabled: &[TaskTypeRecord]) {
    if tool.name.as_ref() != "task_create" {
        return;
    }
    let mut schema = (*tool.input_schema).clone();
    if let Some(properties) = schema
        .get_mut("properties")
        .and_then(serde_json::Value::as_object_mut)
        && let Some(kind) = properties
            .get_mut("kind")
            .and_then(serde_json::Value::as_object_mut)
    {
        kind.remove("enum");
        kind.insert(
            "description".to_owned(),
            serde_json::Value::String(kind_description(enabled)),
        );
    }
    tool.input_schema = Arc::new(schema);
}

fn cache_hints_for_protocol(
    version: Option<rmcp::model::ProtocolVersion>,
) -> (Option<u64>, Option<rmcp::model::CacheScope>) {
    let supports_cache_hints =
        version.is_some_and(|v| v >= rmcp::model::ProtocolVersion::V_2026_07_28);
    (
        supports_cache_hints.then_some(0),
        supports_cache_hints.then_some(rmcp::model::CacheScope::Public),
    )
}

impl AssistantServer {
    pub(crate) fn new(
        harness: Arc<dyn Harness>,
        harness_name: Arc<str>,
        store: Store,
        tasks: TaskRegistry,
    ) -> Self {
        Self {
            harness,
            harness_name,
            store,
            tasks,
            router: Self::tool_router() + crate::mcp::memory::tool_router(),
        }
    }

    /// The harness session to continue, or an error for an unknown or mismatched conversation.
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
        description = "Start an asynchronous assistant task for an enabled task kind from guide (such as ask, clarify, ship, or an operator-defined kind). Returns immediately with a task_id, initial status, and suggested poll_interval_ms; poll task_get until status is completed, failed, or cancelled. Pass the returned conversation_id to continue the same conversation."
    )]
    fn task_create(
        &self,
        Parameters(input): Parameters<TaskCreateInput>,
    ) -> Result<Json<TaskCreated>, String> {
        if input.question.trim().is_empty() {
            return Err("question must not be empty".to_owned());
        }
        if input
            .conversation_id
            .as_deref()
            .is_some_and(|id| id.trim().is_empty())
        {
            return Err("conversation_id must not be empty".to_owned());
        }

        let task_type = self
            .store
            .task_type_get(&input.kind)
            .map_err(storage_error)?
            .ok_or_else(|| format!("unknown task kind: {}", input.kind))?;
        if !task_type.enabled {
            return Err(format!("task kind is disabled: {}", input.kind));
        }

        let session_id = input
            .conversation_id
            .as_deref()
            .map(|id| self.resolve_session(id))
            .transpose()?;
        let ttl = self.tasks.effective_ttl(task_type.ttl_secs);
        let prompt = dispatch_prompt(task_type.acp_command.as_deref(), &input.question);

        let harness = Arc::clone(&self.harness);
        let harness_name = Arc::clone(&self.harness_name);
        let store = self.store.clone();
        let conversation_id = input.conversation_id;
        let created_conversation_id = conversation_id.clone();

        let created = self.tasks.spawn(
            task_type.name,
            created_conversation_id,
            ttl,
            move |handle| async move {
                let (progress_sender, mut progress_receiver) =
                    tokio::sync::mpsc::unbounded_channel();
                let turn = Turn {
                    session_id,
                    question: prompt,
                };
                let ask = harness.ask(turn, progress_sender);
                let forward = async {
                    while let Some(progress) = progress_receiver.recv().await {
                        handle.set_status_message(progress.label());
                    }
                };
                let (outcome, ()) = tokio::join!(ask, forward);
                match outcome {
                    Ok(outcome) => {
                        if handle.is_cancelled() {
                            return;
                        }
                        let inserted_new = conversation_id.is_none();
                        let stored = match conversation_id {
                            Some(id) => store.conversation_touch(&id).map(|()| id),
                            None => random_hex(CONVERSATION_ID_BYTES).and_then(|id| {
                                store
                                    .conversation_insert(&id, &harness_name, &outcome.session_id)
                                    .map(|_| id)
                            }),
                        };
                        match stored {
                            Ok(id) => {
                                if !handle.complete(id.clone(), outcome.answer)
                                    && inserted_new
                                    && let Err(del_err) = store.conversation_delete(&id)
                                {
                                    tracing::warn!(
                                        conversation_id = %id,
                                        %del_err,
                                        "failed to delete orphaned conversation after task cancellation"
                                    );
                                }
                            }
                            Err(err) => handle.fail(storage_error(err)),
                        }
                    }
                    Err(err) => handle.fail(err.to_string()),
                }
            },
        )?;

        Ok(Json(created))
    }

    #[tool(
        description = "Retrieve the current status, progress message, timestamps, conversation_id, and final answer or error for an async task created by task_create."
    )]
    fn task_get(
        &self,
        Parameters(input): Parameters<TaskIdInput>,
    ) -> Result<Json<TaskSnapshot>, String> {
        self.tasks.get(&input.task_id).map(Json)
    }

    #[tool(
        description = "Cancel an active async task created by task_create. Idempotent when the task is already completed, failed, or cancelled."
    )]
    fn task_cancel(
        &self,
        Parameters(input): Parameters<TaskIdInput>,
    ) -> Result<Json<TaskCancelled>, String> {
        self.tasks.cancel(&input.task_id).map(Json)
    }

    #[tool(
        description = "List active and recently retained terminal async tasks ordered newest first."
    )]
    fn task_list(&self) -> Json<TaskListOutput> {
        Json(TaskListOutput {
            tasks: self.tasks.list(),
        })
    }

    #[tool(
        description = "Return the global workflow guide for using these tools together, the live list of enabled task types for task_create, plus a compact user context sentence and hints for missing canonical memory keys. Call this FIRST at the start of a new session before invoking other tools. Read-only; never modifies files or memory."
    )]
    fn guide(&self) -> Result<Json<GuideOutput>, String> {
        let snapshot = build_context_snapshot(&self.store).map_err(storage_error)?;
        let task_types = self
            .store
            .task_type_list_enabled()
            .map_err(storage_error)?
            .into_iter()
            .map(|tt| GuideTaskType {
                usage: format!(
                    "Call task_create with kind=\"{}\", question=\"...\", and optional conversation_id.",
                    tt.name
                ),
                name: tt.name,
                description: tt.description,
            })
            .collect();
        Ok(Json(GuideOutput {
            workflow_guide: WORKFLOW_GUIDE,
            task_types,
            user_context: snapshot.user_context,
            memory_hints: snapshot.memory_hints,
        }))
    }
}

#[tool_handler(router = self.router)]
impl rmcp::ServerHandler for AssistantServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_instructions(WORKFLOW_GUIDE)
    }

    async fn list_tools(
        &self,
        request: Option<rmcp::model::PaginatedRequestParams>,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListToolsResult, rmcp::ErrorData> {
        rmcp::handler::server::common::reject_cursor(request.as_ref())?;
        let enabled = self
            .store
            .task_type_list_enabled()
            .map_err(|err| rmcp::ErrorData::internal_error(storage_error(err), None))?;
        let mut tools = self.router.list_all();
        for tool in &mut tools {
            enrich_task_create_tool(tool, &enabled);
        }
        let (ttl_ms, cache_scope) = cache_hints_for_protocol(context.protocol_version());
        Ok(rmcp::model::ListToolsResult {
            result_type: Some(rmcp::model::ResultType::COMPLETE),
            tools,
            meta: None,
            next_cursor: None,
            ttl_ms,
            cache_scope,
        })
    }

    fn get_tool(&self, name: &str) -> Option<rmcp::model::Tool> {
        let mut tool = self.router.get(name).cloned()?;
        if tool.name.as_ref() == "task_create" {
            match self.store.task_type_list_enabled() {
                Ok(enabled) => enrich_task_create_tool(&mut tool, &enabled),
                Err(err) => {
                    tracing::warn!(%err, "failed to load enabled task types for task_create schema");
                }
            }
        }
        Some(tool)
    }
}

#[cfg(test)]
mod tests {
    use scomp_acp_bridge::{BoxFuture, HarnessError, LoadedSession, Progress, TurnOutcome};
    use scomp_storage::TaskTypeInput;
    use tokio::sync::mpsc::UnboundedSender;

    use super::*;
    use crate::config::TasksConfig;
    use crate::mcp::tasks::TaskStatus;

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
        let tasks = TaskRegistry::new(
            60,
            &TasksConfig {
                retention_margin_secs: 300,
                poll_interval_ms: 500,
            },
        );
        AssistantServer::new(
            Arc::new(DummyHarness),
            Arc::from(harness_name),
            store,
            tasks,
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
    fn assistant_router_exposes_expected_nine_tools() {
        let router = AssistantServer::tool_router() + crate::mcp::memory::tool_router();
        let mut tools = router.list_all();
        tools.sort_by(|a, b| a.name.cmp(&b.name));

        let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
        assert_eq!(
            names,
            [
                "forget",
                "guide",
                "note",
                "recall",
                "search",
                "task_cancel",
                "task_create",
                "task_get",
                "task_list",
            ]
        );
    }

    #[test]
    fn enrich_task_create_updates_kind_description_without_enum() -> TestResult {
        let store = Store::open_in_memory()?;
        let server = test_server(store.clone(), "omp");
        let tool = rmcp::ServerHandler::get_tool(&server, "task_create")
            .ok_or("task_create tool missing")?;
        let kind = tool
            .input_schema
            .get("properties")
            .and_then(|p| p.get("kind"))
            .and_then(serde_json::Value::as_object)
            .ok_or("kind property missing")?;
        assert!(kind.get("enum").is_none());
        let desc = kind
            .get("description")
            .and_then(serde_json::Value::as_str)
            .ok_or("kind description missing")?;
        assert!(desc.contains("ask, clarify, ship"));

        store.task_type_create(
            "review",
            &TaskTypeInput {
                acp_command: Some("/review".to_owned()),
                description: "Review code.".to_owned(),
                ttl_secs: None,
                enabled: true,
            },
        )?;
        store.task_type_set_enabled("ship", false)?;

        let updated = rmcp::ServerHandler::get_tool(&server, "task_create")
            .ok_or("task_create tool missing")?;
        let updated_kind = updated
            .input_schema
            .get("properties")
            .and_then(|p| p.get("kind"))
            .and_then(serde_json::Value::as_object)
            .ok_or("kind property missing")?;
        assert!(updated_kind.get("enum").is_none());
        let updated_desc = updated_kind
            .get("description")
            .and_then(serde_json::Value::as_str)
            .ok_or("kind description missing")?;
        assert!(updated_desc.contains("ask, clarify, review"));
        assert!(!updated_desc.contains("ship"));
        Ok(())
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
    fn server_info_advertises_tools_only_without_tasks_extension() -> TestResult {
        use rmcp::ServerHandler;

        let server = test_server(Store::open_in_memory()?, "omp");
        let info = server.get_info();
        assert!(info.capabilities.tools.is_some());
        assert!(info.capabilities.extensions.is_none());
        assert_eq!(info.instructions.as_deref(), Some(WORKFLOW_GUIDE));
        Ok(())
    }

    #[test]
    fn task_create_validates_inputs_and_task_type_state() -> TestResult {
        let store = Store::open_in_memory()?;
        store.task_type_set_enabled("ship", false)?;
        let server = test_server(store, "omp");

        assert_eq!(
            server
                .task_create(Parameters(TaskCreateInput {
                    kind: "ask".to_owned(),
                    question: "   ".to_owned(),
                    conversation_id: None,
                }))
                .err()
                .as_deref(),
            Some("question must not be empty")
        );
        assert_eq!(
            server
                .task_create(Parameters(TaskCreateInput {
                    kind: "ask".to_owned(),
                    question: "hi".to_owned(),
                    conversation_id: Some("  ".to_owned()),
                }))
                .err()
                .as_deref(),
            Some("conversation_id must not be empty")
        );
        assert_eq!(
            server
                .task_create(Parameters(TaskCreateInput {
                    kind: "missing".to_owned(),
                    question: "hi".to_owned(),
                    conversation_id: None,
                }))
                .err()
                .as_deref(),
            Some("unknown task kind: missing")
        );
        assert_eq!(
            server
                .task_create(Parameters(TaskCreateInput {
                    kind: "ship".to_owned(),
                    question: "hi".to_owned(),
                    conversation_id: None,
                }))
                .err()
                .as_deref(),
            Some("task kind is disabled: ship")
        );
        Ok(())
    }

    #[tokio::test]
    async fn task_create_runs_and_transitions_on_harness_error() -> TestResult {
        let server = test_server(Store::open_in_memory()?, "omp");
        let created = server.task_create(Parameters(TaskCreateInput {
            kind: "ask".to_owned(),
            question: "hello".to_owned(),
            conversation_id: None,
        }))?;
        assert_eq!(created.0.kind, "ask");
        assert_eq!(created.0.status, TaskStatus::Working);

        server.tasks.wait_for_task(&created.0.task_id).await;
        let snapshot = server.task_get(Parameters(TaskIdInput {
            task_id: created.0.task_id,
        }))?;
        assert_eq!(snapshot.0.status, TaskStatus::Failed);
        assert!(snapshot.0.error.is_some());
        Ok(())
    }

    #[test]
    fn kind_description_handles_empty_list() {
        assert_eq!(
            kind_description(&[]),
            "Enabled task type name from `guide`. No task types are currently enabled."
        );
    }

    #[test]
    fn cache_hints_gated_by_protocol_version() {
        assert_eq!(cache_hints_for_protocol(None), (None, None));
        assert_eq!(
            cache_hints_for_protocol(Some(rmcp::model::ProtocolVersion::V_2025_03_26)),
            (None, None)
        );
        assert_eq!(
            cache_hints_for_protocol(Some(rmcp::model::ProtocolVersion::V_2026_07_28)),
            (Some(0), Some(rmcp::model::CacheScope::Public))
        );
    }

    #[test]
    fn guide_returns_live_task_types_workflow_context_and_missing_hints() -> TestResult {
        let store = Store::open_in_memory()?;
        let server = test_server(store.clone(), "omp");

        let empty = server.guide()?;
        assert_eq!(empty.0.workflow_guide, WORKFLOW_GUIDE);
        let seeded_names: Vec<&str> = empty.0.task_types.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(seeded_names, ["ask", "clarify", "ship"]);
        assert_eq!(
            empty.0.task_types[0].usage,
            "Call task_create with kind=\"ask\", question=\"...\", and optional conversation_id."
        );
        assert_eq!(empty.0.user_context, None);
        assert_eq!(
            empty.0.memory_hints.as_deref(),
            Some(
                "If the user mentions these details, store them with note using: identity.assistant_name (assistant name), identity.user_name (user name), preferences.language (preferred language), preferences.style (tone or style). Do not ask proactively just to fill them."
            )
        );

        store.task_type_create(
            "review",
            &TaskTypeInput {
                acp_command: Some("/review".to_owned()),
                description: "Review changes.".to_owned(),
                ttl_secs: None,
                enabled: true,
            },
        )?;
        store.task_type_set_enabled("clarify", false)?;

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
        let live_names: Vec<&str> = partial
            .0
            .task_types
            .iter()
            .map(|t| t.name.as_str())
            .collect();
        assert_eq!(live_names, ["ask", "review", "ship"]);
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
