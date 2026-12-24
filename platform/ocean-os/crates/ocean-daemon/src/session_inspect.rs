//! What a client shows about a session besides its transcript: the instruction
//! files a turn loads, what the session changed, and its handover.

use std::path::PathBuf;

use axum::{
    extract::{rejection::JsonRejection, Path, Query, State},
    http::StatusCode,
    Json,
};
use ocean_agent::HandoffError;
use ocean_core::{HandoffRequest, SessionDiff, SessionId};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{session_diff::Work, AppState};

type Answer = (StatusCode, Json<Value>);

fn refusal(status: StatusCode, error: impl std::fmt::Display) -> Answer {
    (
        status,
        Json(json!({ "ok": false, "error": error.to_string() })),
    )
}

#[derive(Deserialize)]
pub(super) struct FolderQuery {
    cwd: PathBuf,
    client_type: Option<String>,
}

/// `GET /v1/agent/rules?cwd=&client_type=`: the instruction files a turn there
/// loads, by name and size, in the order the model reads them.
pub(super) async fn rules(
    State(state): State<AppState>,
    Query(query): Query<FolderQuery>,
) -> Answer {
    let read = tokio::task::spawn_blocking(move || {
        state
            .runtime
            .rules_files(&query.cwd, query.client_type.as_deref())
    });
    match read.await {
        Ok(Ok(files)) => (StatusCode::OK, Json(json!({ "ok": true, "files": files }))),
        Ok(Err(error)) => refusal(StatusCode::BAD_REQUEST, format!("{error:#}")),
        Err(_) => refusal(
            StatusCode::INTERNAL_SERVER_ERROR,
            "the rules could not be read",
        ),
    }
}

/// `GET /v1/sessions/{id}/diff`: what the session changed in its folder.
pub(super) async fn diff(
    State(state): State<AppState>,
    Path(session_id): Path<SessionId>,
) -> Answer {
    match changes(&state, session_id, true).await {
        Ok(diff) => (StatusCode::OK, Json(json!({ "ok": true, "diff": diff }))),
        Err(refused) => refused,
    }
}

async fn changes(state: &AppState, id: SessionId, patches: bool) -> Result<SessionDiff, Answer> {
    let runtime = state.runtime.clone();
    let read = tokio::task::spawn_blocking(move || {
        let session = runtime.session_detail_optional(id)?;
        anyhow::Ok(session.map(|session| Work::of(&session)))
    });
    match read.await.unwrap_or_else(|error| Err(error.into())) {
        Ok(Some(Some(work))) => Ok(work.diff(patches).await),
        Ok(Some(None)) => Ok(SessionDiff {
            notes: vec!["This session has no folder.".into()],
            ..SessionDiff::default()
        }),
        Ok(None) => Err(refusal(StatusCode::NOT_FOUND, "session not found")),
        Err(error) => {
            tracing::warn!(session_id = %id, %error, "failed to read session for its diff");
            Err(refusal(
                StatusCode::INTERNAL_SERVER_ERROR,
                "session could not be read",
            ))
        }
    }
}

/// `POST /v1/sessions/{id}/handoff`: writes a handover into the session's
/// workspace. No model is asked.
pub(super) async fn write_handoff(
    State(state): State<AppState>,
    Path(session_id): Path<SessionId>,
    body: Result<Json<HandoffRequest>, JsonRejection>,
) -> Answer {
    let Ok(Json(request)) = body else {
        return refusal(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let changes = match changes(&state, session_id, false).await {
        Ok(changes) => changes,
        Err(refused) => return refused,
    };
    let written = tokio::task::spawn_blocking(move || {
        state
            .runtime
            .write_handoff(session_id, request.note.as_deref(), &changes)
    });
    match written.await.unwrap_or_else(|error| Err(error.into())) {
        Ok(Some(handoff)) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "handoff": handoff })),
        ),
        Ok(None) => refusal(StatusCode::NOT_FOUND, "session not found"),
        Err(error) => match error.downcast_ref::<HandoffError>() {
            Some(refused @ HandoffError::RoomSession) => refusal(StatusCode::FORBIDDEN, refused),
            Some(refused) => refusal(StatusCode::CONFLICT, refused),
            None => {
                tracing::warn!(%session_id, error = %format_args!("{error:#}"), "failed to write a handover");
                refusal(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "the handover could not be written",
                )
            }
        },
    }
}

/// `GET /v1/agent/handoff?cwd=`: the newest handover in the workspace, or null.
pub(super) async fn latest_handoff(
    State(state): State<AppState>,
    Query(query): Query<FolderQuery>,
) -> Answer {
    let read = tokio::task::spawn_blocking(move || state.runtime.latest_handoff(&query.cwd));
    match read.await.unwrap_or_else(|error| Err(error.into())) {
        Ok(handoff) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "handoff": handoff })),
        ),
        Err(error) => {
            tracing::warn!(error = %format_args!("{error:#}"), "failed to read the newest handover");
            refusal(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the handover could not be read",
            )
        }
    }
}

#[cfg(test)]
#[path = "../tests/session_inspect/routes.rs"]
mod tests;
