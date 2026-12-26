//! What a client shows about a session besides its transcript: the instruction
//! files a turn loads, what the session changed, and its handover.

use std::path::PathBuf;

use axum::{
    extract::{rejection::JsonRejection, Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use ocean_agent::{skills, HandoffError, ProjectSource};
use ocean_core::{FolderRules, HandoffRequest, SessionDiff, SessionId};
use ocean_spawn::folder::{read_about, read_in, NoAnswer};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    devices::routes::{fields, Body},
    filesystem::no_answer,
    room_agent_authority::{operator, ApiError},
    room_resources::FOLDER_DOES_NOT_ANSWER,
    session_diff::Work,
    AppState,
};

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
/// loads, by name and size, in the order the model reads them, and how many
/// skills of the project wait for the owner's trust.
pub(super) async fn rules(
    State(state): State<AppState>,
    Query(query): Query<FolderQuery>,
) -> Answer {
    let folder = query.cwd.clone();
    let read = read_in(&folder, move || {
        let client = query.client_type.as_deref();
        anyhow::Ok(FolderRules {
            files: state.runtime.rules_files(&query.cwd, client)?,
            untrusted_skills: skills::untrusted(state.runtime.config_dir(), &query.cwd)?,
        })
    });
    match read.await {
        Ok(Ok(rules)) => {
            let mut answer = json!(rules);
            answer["ok"] = true.into();
            (StatusCode::OK, Json(answer))
        }
        Ok(Err(error)) => refusal(StatusCode::BAD_REQUEST, format!("{error:#}")),
        Err(silent) => no_answer(silent),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Trust {
    root: PathBuf,
    sources: Vec<ProjectSource>,
}

/// `POST /v1/agent/rules/trust`: use a project's own skills, and what else
/// `sources` stand for in `[[project_compatibility]]`. Only for the owner.
pub(super) async fn trust(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Body<Trust>,
) -> Result<Json<Value>, ApiError> {
    operator(&state, &headers)?;
    let Trust { root, sources } = fields(body)?;
    let folder = root.clone();
    let write = read_in(&folder, move || {
        skills::trust(state.runtime.config_dir(), &root, &sources)
    });
    let written = write.await.map_err(|_| {
        ApiError::service_unavailable(FOLDER_DOES_NOT_ANSWER)
            .saying("The disk with this project does not answer. Try again once it does.")
    })?;
    written.map_err(|error| {
        tracing::warn!(error = format!("{error:#}"), "a project is not trusted");
        ApiError::conflict("project_not_trusted")
            .saying("Ocean could not write this to ocean.toml. Its log says why.")
    })?;
    Ok(Json(json!({ "ok": true })))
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
    let read = state.runtime.session_work(id).await;
    match read.map(|session| session.map(Work::of)) {
        Ok(Some(Some(work))) => Ok(work.diff(patches).await),
        Ok(Some(None)) => Ok(SessionDiff {
            notes: vec!["This session has no folder.".into()],
            ..SessionDiff::default()
        }),
        Ok(None) => Err(refusal(StatusCode::NOT_FOUND, "session not found")),
        Err(error) if error.is::<NoAnswer>() => Err(no_answer(NoAnswer)),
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
    let folder = PathBuf::from(&changes.root);
    let written = read_about(&folder, session_id, move || {
        let note = request.note.as_deref();
        state.runtime.write_handoff(session_id, note, &changes)
    });
    match written.await.unwrap_or_else(|silent| Err(silent.into())) {
        Ok(Some(handoff)) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "handoff": handoff })),
        ),
        Ok(None) => refusal(StatusCode::NOT_FOUND, "session not found"),
        Err(error) if error.is::<NoAnswer>() => no_answer(NoAnswer),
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
    let folder = query.cwd.clone();
    let read = read_in(&folder, move || state.runtime.latest_handoff(&query.cwd));
    match read.await {
        Err(silent) => no_answer(silent),
        Ok(Ok(handoff)) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "handoff": handoff })),
        ),
        Ok(Err(error)) => {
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
