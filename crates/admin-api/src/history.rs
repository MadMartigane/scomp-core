use axum::extract::{FromRef, Path, Request, State};
use axum::http::StatusCode;
use axum::http::header::{CACHE_CONTROL, HeaderValue};
use axum::middleware::Next;
use axum::response::Response;
use axum::routing::get;
use axum::{Json, Router};
use scomp_acp_bridge::{Harness, HarnessError, ReplayedItem};
use scomp_storage::Store;

use crate::AdminState;
use crate::routes::ApiError;

use std::sync::Arc;

#[derive(Clone)]
pub struct HistoryState {
    store: Store,
    harness: Option<(Arc<str>, Arc<dyn Harness>)>,
}

impl HistoryState {
    #[must_use]
    pub fn new(store: Store, harness_name: Arc<str>, harness: Arc<dyn Harness>) -> Self {
        Self {
            store,
            harness: Some((harness_name, harness)),
        }
    }
}

impl FromRef<AdminState> for HistoryState {
    fn from_ref(state: &AdminState) -> Self {
        Self {
            store: state.store.clone(),
            harness: state.harness.clone(),
        }
    }
}

#[derive(serde::Serialize)]
struct ConversationHistoryResponse {
    conversation_id: String,
    harness: String,
    session_id: String,
    items: Vec<ReplayedItem>,
}

fn harness_history_error(error: HarnessError) -> ApiError {
    let status = match &error {
        HarnessError::LoadUnsupported => StatusCode::NOT_IMPLEMENTED,
        HarnessError::Busy => StatusCode::CONFLICT,
        // Both timeout causes (idle window vs total cap) map to 504; the
        // cause-specific pinned Display message is surfaced via
        // `error.to_string()` in the response body below.
        HarnessError::TimedOut { .. } | HarnessError::LoadTimedOut { .. } => {
            StatusCode::GATEWAY_TIMEOUT
        }
        _ => StatusCode::BAD_GATEWAY,
    };
    match &error {
        HarnessError::LoadUnsupported
        | HarnessError::Busy
        | HarnessError::TimedOut { .. }
        | HarnessError::LoadTimedOut { .. }
        | HarnessError::ReplayTooLarge => ApiError::new(status, error.to_string()),
        _ => {
            tracing::error!(%error, "harness session loading failed");
            ApiError::new(status, "harness session loading failed")
        }
    }
}

async fn get_conversation_history(
    State(state): State<HistoryState>,
    Path(id): Path<String>,
) -> Result<Json<ConversationHistoryResponse>, ApiError> {
    let conversation = state
        .store
        .conversation_get(&id)?
        .ok_or_else(|| ApiError::not_found("conversation not found"))?;
    let (active_name, harness) = state.harness.as_ref().ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "harness session loading is unavailable",
        )
    })?;
    if conversation.harness != active_name.as_ref() {
        return Err(ApiError::conflict(format!(
            "conversation {id} belongs to harness {}, but the active harness is {active_name}",
            conversation.harness
        )));
    }
    let loaded = harness
        .load_session(conversation.session_id.clone())
        .await
        .map_err(harness_history_error)?;
    Ok(Json(ConversationHistoryResponse {
        conversation_id: conversation.conversation_id,
        harness: conversation.harness,
        session_id: loaded.session_id,
        items: loaded.items,
    }))
}

pub async fn no_store(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub fn routes<S>() -> Router<S>
where
    HistoryState: FromRef<S>,
    S: Clone + Send + Sync + 'static,
{
    Router::new().route("/conversations/{id}/history", get(get_conversation_history))
}

pub fn router(state: HistoryState) -> Router {
    routes().with_state(state)
}
