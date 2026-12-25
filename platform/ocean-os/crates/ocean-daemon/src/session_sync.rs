//! `GET /v1/sessions/{id}/sync`: a session and the point in its events that it
//! belongs to, for a client that opens the session or has lost track of it.

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use ocean_agent::{SessionOperationLease, SessionWindow};
use ocean_agent_sdk::AgentSessionId;
use ocean_core::{SessionDetail, SessionId, SessionSyncResponse, SessionSyncSnapshot};
use serde::Deserialize;

use super::{enrich_session_detail, AppState};

#[derive(Debug, Default, Deserialize)]
pub(super) struct SyncQuery {
    /// Send [`SessionSyncResponse::window`] too, with at most this many messages.
    limit: Option<usize>,
    /// Send it also while an operation is active.
    #[serde(default)]
    running: bool,
}

type Read = (Option<SessionSyncSnapshot>, Option<SessionDetail>);

/// Fence capture precedes the read, which the lease protects. Clients replace from
/// the answer and replay after the fence, with typed reset-required recovery if the
/// global ring evicted it.
pub(super) async fn session_sync(
    State(state): State<AppState>,
    Path(session_id): Path<SessionId>,
    Query(query): Query<SyncQuery>,
) -> (StatusCode, Json<SessionSyncResponse>) {
    let window = query.limit.map(|limit| SessionWindow {
        limit: Some(limit),
        ..Default::default()
    });
    let mut answer = SessionSyncResponse {
        ok: false,
        session_id,
        snapshot: None,
        fence: None,
        window: None,
        error: None,
    };
    let lease = state.runtime.try_session_operation(session_id).ok();
    let idle = lease.is_some();
    if !idle {
        answer.error = Some("session has an active operation; try again shortly".into());
        if !query.running || window.is_none() {
            return (StatusCode::CONFLICT, Json(answer));
        }
    }
    let fence = state
        .agent_events
        .emit_session_fence(AgentSessionId(session_id));
    let (status, error) = match read(&state, session_id, lease, window).await {
        Ok(Some((snapshot, window))) => {
            answer.snapshot = snapshot;
            answer.fence = Some(fence);
            if let Some(mut window) = window {
                enrich_session_detail(&state, &mut window).await;
                answer.window = Some(Box::new(window));
            }
            answer.ok = idle;
            let status = if idle {
                StatusCode::OK
            } else {
                StatusCode::CONFLICT
            };
            return (status, Json(answer));
        }
        Ok(None) => (StatusCode::NOT_FOUND, "session not found"),
        Err(error) => {
            tracing::warn!(%session_id, error = %error, "session sync failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "internal server error")
        }
    };
    answer.error = Some(error.into());
    (status, Json(answer))
}

/// With a lease, both parts show the same state. Without one an operation goes on,
/// and only what it saved so far can be read.
async fn read(
    state: &AppState,
    session_id: SessionId,
    lease: Option<SessionOperationLease>,
    window: Option<SessionWindow>,
) -> anyhow::Result<Option<Read>> {
    let runtime = state.runtime.clone();
    tokio::task::spawn_blocking(move || match (lease, window) {
        (Some(lease), window) => {
            let synced = runtime.sync_session_with_lease(&lease, window)?;
            Ok(synced.map(|(snapshot, window)| (Some(snapshot), window)))
        }
        (None, Some(window)) => {
            let read = runtime.session_window(session_id, window)?;
            Ok(read.map(|window| (None, Some(window))))
        }
        (None, None) => Ok(None),
    })
    .await?
}

#[cfg(test)]
mod tests;
