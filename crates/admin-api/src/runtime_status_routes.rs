//! Protected `/api/runtime/status` endpoint: a wait-free, O(1) snapshot of the
//! active harness and the active-task counter, polled by the admin UI.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};

use crate::AdminState;
use crate::routes::ApiError;

#[derive(serde::Serialize)]
struct ActiveHarnessStatus {
    #[serde(serialize_with = "serialize_arc_str")]
    name: Arc<str>,
    spawned: bool,
    active_turns: u64,
}

#[derive(serde::Serialize)]
struct RuntimeStatusResponse {
    active_harness: ActiveHarnessStatus,
    active_tasks: u64,
}

/// Serializes an `Arc<str>` as a plain JSON string, borrowing the text
/// instead of copying it.
fn serialize_arc_str<S>(value: &Arc<str>, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(value.as_ref())
}

fn runtime_status_unavailable() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "runtime status unavailable",
    )
}

/// Read-only runtime snapshot: one `Arc<str>` clone, one wait-free
/// `Harness::status()` atomic read, and one atomic counter load. No Store
/// access, no mutex, and no await on shared state, so the handler is O(1)
/// and non-blocking by construction. The response carries no env values, no
/// command/args, and no `HarnessError` details.
async fn get_runtime_status(
    State(state): State<AdminState>,
) -> Result<Json<RuntimeStatusResponse>, ApiError> {
    let (name, harness) = state
        .harness
        .as_ref()
        .ok_or_else(runtime_status_unavailable)?;
    let counter = state
        .active_task_counter
        .as_ref()
        .ok_or_else(runtime_status_unavailable)?;
    let status = harness.status();
    Ok(Json(RuntimeStatusResponse {
        active_harness: ActiveHarnessStatus {
            name: Arc::clone(name),
            spawned: status.spawned,
            active_turns: status.active_turns,
        },
        active_tasks: counter.load(Ordering::Relaxed),
    }))
}

/// Protected `/api/runtime/status` route.
pub(crate) fn routes() -> Router<AdminState> {
    Router::new().route("/api/runtime/status", get(get_runtime_status))
}
