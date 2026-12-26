//! The saved notes for their owner: anybody at this computer reads them, and the
//! owner's key adds one and forgets one. It also says what became of a job's work, and
//! so whether others hear what the job learned. Notes of the Rooms stay in the Rooms.

use std::path::PathBuf;

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use ocean_agent::{AgentRuntime, FolderError, MemoryError, WorkOutcome};
use ocean_spawn::folder::look_in_time;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    devices::routes::{fields, Body},
    room_agent_authority::{operator, ApiError},
    AppState,
};

type Answer = Result<Json<Value>, ApiError>;

/// So many notes a list has.
const LISTED: usize = 500;
const UNAVAILABLE: &str = "Ocean cannot use its saved notes now. Its log says why.";

#[derive(Deserialize)]
pub(super) struct Question {
    #[serde(default)]
    q: String,
}

/// `GET /v1/memory?q=`: the owner's own notes and those of all projects. With a
/// question those with more of its words come first, and otherwise the newest.
pub(super) async fn list(
    State(state): State<AppState>,
    Query(Question { q }): Query<Question>,
) -> (StatusCode, Json<Value>) {
    match with_notes(state, move |runtime| runtime.list_memories(&q, LISTED)).await {
        Ok(notes) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "memories": notes })),
        ),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": UNAVAILABLE })),
        ),
    }
}

/// `cwd` is the folder in whose project the note counts. Without it the note counts
/// in every project.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NewNote {
    text: String,
    cwd: Option<PathBuf>,
}

/// `POST /v1/memory`: save a note, unless one says the same or nearly.
pub(super) async fn save(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Body<NewNote>,
) -> Answer {
    operator(&state, &headers)?;
    let NewNote { text, cwd } = fields(body)?;
    if let Some(folder) = &cwd {
        let look = look_in_time(folder).await;
        look.map_err(|_| refusal(FolderError::NoAnswer.into()))?;
    }
    let saved = with_notes(state, move |runtime| {
        runtime.save_memory(&text, cwd.as_deref())
    });
    let mut answer = json!(saved.await?);
    answer["ok"] = true.into();
    Ok(Json(answer))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Seen {
    revision: u64,
}

/// `POST /v1/memory/{id}/forget`: remove a note as it was at this revision.
pub(super) async fn forget(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Body<Seen>,
) -> Answer {
    operator(&state, &headers)?;
    let Seen { revision } = fields(body)?;
    with_notes(state, move |runtime| runtime.forget_memory(id, revision)).await?;
    Ok(Json(json!({ "ok": true })))
}

/// `POST /v1/memory/outcome`: the work of a job was merged, dropped or taken back. Other
/// chats get its lessons only when it was merged, and its own chat is told.
pub(super) async fn outcome(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Body<WorkOutcome>,
) -> Answer {
    operator(&state, &headers)?;
    let outcome = fields(body)?;
    if !outcome.is_valid() {
        return Err(ApiError::bad_request("invalid_request"));
    }
    let lease = state.runtime.session_operation_soon(outcome.session_id);
    let lease = lease.await.map_err(|_| {
        ApiError::conflict("session_busy")
            .saying("Nothing is changed: this chat works. Send it again when it is done.")
    })?;
    let settled = with_notes(state, move |runtime| runtime.settle_work(&lease, &outcome));
    let mut answer = json!(settled.await?);
    answer["ok"] = true.into();
    Ok(Json(answer))
}

/// Works on a thread that may wait for the disk.
async fn with_notes<T: Send + 'static>(
    state: AppState,
    work: impl FnOnce(&AgentRuntime) -> anyhow::Result<T> + Send + 'static,
) -> Result<T, ApiError> {
    let done = tokio::task::spawn_blocking(move || work(&state.runtime)).await;
    done.unwrap_or_else(|error| Err(error.into()))
        .map_err(refusal)
}

fn refusal(error: anyhow::Error) -> ApiError {
    match error.downcast_ref::<FolderError>() {
        Some(FolderError::NotFound) => {
            return ApiError::bad_request("folder_not_found")
                .saying("Nothing is saved: Ocean does not find that folder on its computer.");
        }
        Some(FolderError::NoAnswer) => {
            return ApiError::service_unavailable("folder_does_not_answer")
                .saying("Nothing is saved: the disk with that folder does not answer.");
        }
        None => {}
    }
    match error.downcast_ref::<MemoryError>() {
        Some(MemoryError::NotFound) => {
            ApiError::not_found("note_not_found").saying("This note is gone already.")
        }
        Some(MemoryError::Conflict) => ApiError::conflict("note_changed")
            .saying("This note has changed since you saw it. Look at it again."),
        Some(MemoryError::Credential) => ApiError::bad_request("note_has_a_credential").saying(
            "Nothing is saved: this looks like a password or a key, and models read the notes.",
        ),
        Some(MemoryError::BadInput(_)) => ApiError::bad_request("note_refused")
            .saying("Nothing is saved: a note has 1 to 4,000 characters."),
        _ => {
            tracing::warn!(
                error = format!("{error:#}"),
                "the saved notes cannot be used"
            );
            ApiError::internal("notes_unavailable").saying(UNAVAILABLE)
        }
    }
}

#[cfg(test)]
mod tests;
