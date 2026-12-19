//! JSON API: tokens, memory and conversations.

use std::borrow::Cow;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::http::header::{CACHE_CONTROL, HeaderValue};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use scomp_acp_bridge::{HarnessError, ReplayedItem};
use scomp_storage::{ApiToken, Conversation, GLOBAL_SECTOR, MemoryEntry, StoreError};

use crate::{AdminState, auth};

const TOKEN_NAME_MAX_CHARS: usize = 64;

/// Error answered as `{"error": "<message>"}`.
pub(crate) struct ApiError {
    status: StatusCode,
    message: Cow<'static, str>,
}

impl ApiError {
    pub(crate) fn new(status: StatusCode, message: impl Into<Cow<'static, str>>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    pub(crate) fn bad_request(message: impl Into<Cow<'static, str>>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    pub(crate) fn not_found(message: impl Into<Cow<'static, str>>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }

    pub(crate) fn conflict(message: impl Into<Cow<'static, str>>) -> Self {
        Self::new(StatusCode::CONFLICT, message)
    }

    pub(crate) fn forbidden(message: impl Into<Cow<'static, str>>) -> Self {
        Self::new(StatusCode::FORBIDDEN, message)
    }

    pub(crate) fn internal(message: impl Into<Cow<'static, str>>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    }
}

impl From<StoreError> for ApiError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::NotFound(message) => Self::not_found(message),
            StoreError::InvalidInput(message) => Self::bad_request(message),
            StoreError::Conflict(message) => Self::conflict(message),
            StoreError::Forbidden(message) => Self::forbidden(message),
            other => {
                tracing::error!(%other, "store operation failed");
                Self::internal("internal error")
            }
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(serde_json::json!({ "error": self.message })),
        )
            .into_response()
    }
}

#[derive(serde::Deserialize)]
struct NewToken {
    name: String,
}

#[derive(serde::Serialize)]
struct IssuedToken {
    token: ApiToken,
    secret: String,
}

impl From<(ApiToken, String)> for IssuedToken {
    fn from((token, secret): (ApiToken, String)) -> Self {
        Self { token, secret }
    }
}

fn token_not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "token not found or revoked")
}

fn token_not_deletable() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "token not found or not revoked")
}

async fn list_tokens(State(state): State<AdminState>) -> Result<Json<Vec<ApiToken>>, ApiError> {
    Ok(Json(state.store.token_list()?))
}

async fn create_token(
    State(state): State<AdminState>,
    Json(body): Json<NewToken>,
) -> Result<(StatusCode, Json<IssuedToken>), ApiError> {
    let name = body.name.trim();
    if !(1..=TOKEN_NAME_MAX_CHARS).contains(&name.chars().count()) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "name must be 1 to 64 characters",
        ));
    }
    let issued = state.store.token_create(name)?;
    Ok((StatusCode::CREATED, Json(issued.into())))
}

async fn rotate_token(
    State(state): State<AdminState>,
    Path(id): Path<i64>,
) -> Result<Json<IssuedToken>, ApiError> {
    let issued = state.store.token_rotate(id)?.ok_or_else(token_not_found)?;
    Ok(Json(issued.into()))
}

async fn revoke_token(
    State(state): State<AdminState>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    if state.store.token_revoke(id)? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(token_not_found())
    }
}

async fn delete_token(
    State(state): State<AdminState>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    if state.store.token_delete(id)? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(token_not_deletable())
    }
}

async fn list_memory(State(state): State<AdminState>) -> Result<Json<Vec<MemoryEntry>>, ApiError> {
    Ok(Json(state.store.memory_list(GLOBAL_SECTOR, None)?))
}

#[derive(serde::Serialize)]
struct ConversationHistoryResponse {
    conversation_id: String,
    harness: String,
    session_id: String,
    items: Vec<ReplayedItem>,
}

fn harness_api_error(error: HarnessError) -> ApiError {
    let status = match error {
        HarnessError::LoadUnsupported => StatusCode::NOT_IMPLEMENTED,
        HarnessError::Busy => StatusCode::CONFLICT,
        HarnessError::TimedOut(_) => StatusCode::GATEWAY_TIMEOUT,
        _ => StatusCode::BAD_GATEWAY,
    };
    ApiError::new(status, error.to_string())
}

async fn get_conversation_history(
    State(state): State<AdminState>,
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
        .map_err(harness_api_error)?;
    Ok(Json(ConversationHistoryResponse {
        conversation_id: conversation.conversation_id,
        harness: conversation.harness,
        session_id: loaded.session_id,
        items: loaded.items,
    }))
}

async fn list_conversations(
    State(state): State<AdminState>,
) -> Result<Json<Vec<Conversation>>, ApiError> {
    Ok(Json(state.store.conversation_list()?))
}

async fn no_store(request: axum::extract::Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// All `/api/*` routes; everything except login requires a session.
pub(crate) fn api(state: AdminState) -> Router {
    let protected = Router::new()
        .route("/api/logout", post(auth::logout))
        .route("/api/session", get(auth::session))
        .route("/api/tokens", get(list_tokens).post(create_token))
        .route("/api/tokens/{id}", delete(delete_token))
        .route("/api/tokens/{id}/rotate", post(rotate_token))
        .route("/api/tokens/{id}/revoke", post(revoke_token))
        .route("/api/memory", get(list_memory))
        .route("/api/conversations", get(list_conversations))
        .route(
            "/api/conversations/{id}/history",
            get(get_conversation_history),
        )
        .merge(crate::router_routes::routes())
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_session,
        ));
    Router::new()
        .route("/api/login", post(auth::login))
        .merge(protected)
        .layer(middleware::from_fn(no_store))
        .with_state(state)
}
