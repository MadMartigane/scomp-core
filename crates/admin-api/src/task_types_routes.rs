//! Protected `/api/task-types` CRUD endpoints for custom async MCP task types.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use scomp_storage::{TaskTypeInput, TaskTypeRecord};

use crate::AdminState;
use crate::routes::ApiError;

fn default_true() -> bool {
    true
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateTaskTypeRequest {
    name: String,
    #[serde(default)]
    acp_command: Option<String>,
    description: String,
    #[serde(default)]
    ttl_secs: Option<u64>,
    #[serde(default = "default_true")]
    enabled: bool,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateTaskTypeRequest {
    #[serde(default)]
    acp_command: Option<String>,
    description: String,
    #[serde(default)]
    ttl_secs: Option<u64>,
    enabled: bool,
}

fn task_type_not_found(name: &str) -> ApiError {
    ApiError::not_found(format!("task type '{name}' not found"))
}

async fn list_task_types(
    State(state): State<AdminState>,
) -> Result<Json<Vec<TaskTypeRecord>>, ApiError> {
    Ok(Json(state.store.task_type_list()?))
}

async fn create_task_type(
    State(state): State<AdminState>,
    Json(body): Json<CreateTaskTypeRequest>,
) -> Result<(StatusCode, Json<TaskTypeRecord>), ApiError> {
    let input = TaskTypeInput {
        acp_command: body.acp_command,
        description: body.description,
        ttl_secs: body.ttl_secs,
        enabled: body.enabled,
    };
    let created = state.store.task_type_create(&body.name, &input)?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn get_task_type(
    State(state): State<AdminState>,
    Path(name): Path<String>,
) -> Result<Json<TaskTypeRecord>, ApiError> {
    let record = state
        .store
        .task_type_get(&name)?
        .ok_or_else(|| task_type_not_found(&name))?;
    Ok(Json(record))
}

async fn update_task_type(
    State(state): State<AdminState>,
    Path(name): Path<String>,
    Json(body): Json<UpdateTaskTypeRequest>,
) -> Result<Json<TaskTypeRecord>, ApiError> {
    let input = TaskTypeInput {
        acp_command: body.acp_command,
        description: body.description,
        ttl_secs: body.ttl_secs,
        enabled: body.enabled,
    };
    let updated = state.store.task_type_update(&name, &input)?;
    Ok(Json(updated))
}

async fn enable_task_type(
    State(state): State<AdminState>,
    Path(name): Path<String>,
) -> Result<Json<TaskTypeRecord>, ApiError> {
    let updated = state.store.task_type_set_enabled(&name, true)?;
    Ok(Json(updated))
}

async fn disable_task_type(
    State(state): State<AdminState>,
    Path(name): Path<String>,
) -> Result<Json<TaskTypeRecord>, ApiError> {
    let updated = state.store.task_type_set_enabled(&name, false)?;
    Ok(Json(updated))
}

async fn delete_task_type(
    State(state): State<AdminState>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    if state.store.task_type_delete(&name)? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(task_type_not_found(&name))
    }
}

/// Protected `/api/task-types` routes.
pub(crate) fn routes() -> Router<AdminState> {
    Router::new()
        .route(
            "/api/task-types",
            get(list_task_types).post(create_task_type),
        )
        .route(
            "/api/task-types/{name}",
            get(get_task_type)
                .put(update_task_type)
                .delete(delete_task_type),
        )
        .route("/api/task-types/{name}/enable", post(enable_task_type))
        .route("/api/task-types/{name}/disable", post(disable_task_type))
}
