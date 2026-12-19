use std::borrow::Cow;
use std::sync::Arc;

use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::http::header::{CACHE_CONTROL, HeaderValue};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use scomp_acp_bridge::{Harness, HarnessError, ReplayedItem};
use scomp_storage::Store;

use crate::AdminState;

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

    pub(crate) fn from_admin(state: &AdminState) -> Self {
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

pub struct HistoryError {
    status: StatusCode,
    message: Cow<'static, str>,
}

impl HistoryError {
    fn new(status: StatusCode, message: impl Into<Cow<'static, str>>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
}

impl IntoResponse for HistoryError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(serde_json::json!({ "error": self.message })),
        )
            .into_response()
    }
}

fn harness_history_error(error: HarnessError) -> HistoryError {
    let status = match &error {
        HarnessError::LoadUnsupported => StatusCode::NOT_IMPLEMENTED,
        HarnessError::Busy => StatusCode::CONFLICT,
        HarnessError::TimedOut(_) | HarnessError::LoadTimedOut(_) => StatusCode::GATEWAY_TIMEOUT,
        _ => StatusCode::BAD_GATEWAY,
    };
    match &error {
        HarnessError::LoadUnsupported
        | HarnessError::Busy
        | HarnessError::TimedOut(_)
        | HarnessError::LoadTimedOut(_)
        | HarnessError::ReplayTooLarge => HistoryError::new(status, error.to_string()),
        _ => {
            tracing::error!(%error, "harness session loading failed");
            HistoryError::new(status, "harness session loading failed")
        }
    }
}

async fn get_conversation_history(
    State(state): State<HistoryState>,
    Path(id): Path<String>,
) -> Result<Json<ConversationHistoryResponse>, HistoryError> {
    let conversation = match state.store.conversation_get(&id) {
        Ok(Some(conversation)) => conversation,
        Ok(None) => {
            return Err(HistoryError::new(
                StatusCode::NOT_FOUND,
                "conversation not found",
            ));
        }
        Err(error) => {
            tracing::error!(%error, "store operation failed");
            return Err(HistoryError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal error",
            ));
        }
    };
    let (active_name, harness) = state.harness.as_ref().ok_or_else(|| {
        HistoryError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "harness session loading is unavailable",
        )
    })?;
    if conversation.harness != active_name.as_ref() {
        return Err(HistoryError::new(
            StatusCode::CONFLICT,
            format!(
                "conversation {id} belongs to harness {}, but the active harness is {active_name}",
                conversation.harness
            ),
        ));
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

pub fn router(state: HistoryState) -> Router {
    Router::new()
        .route("/conversations/{id}/history", get(get_conversation_history))
        .with_state(state)
}
