//! The daemon's care for the undo store, where turns record what they change, and
//! the routes that list the changes and take them back.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use ocean_agent_sdk::undo::UndoRequest;
use ocean_core::SessionId;
use ocean_runtime::undo::{Refusal, UndoError, UndoStore};
use serde::Serialize;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::filesystem::no_answer;

type Answer = (StatusCode, Json<Value>);

/// How large the store may get. What the last day changed stays even beyond it.
const LIMIT: u64 = 2 * 1024 * 1024 * 1024;
/// Not at once: a daemon that is restarted often would pack projects each time.
const FIRST_CLEAN: Duration = Duration::from_secs(10 * 60);
const CLEAN_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// How long shutdown waits for calls that have just ended. The next start ends
/// the ones that are cut off.
const SETTLE: Duration = Duration::from_secs(5);
/// A turn is over for its client a moment before it gives the session back. An
/// undo waits this long for that.
const TURN_END: Duration = Duration::from_secs(2);

/// Opens the store. Without it turns run as usual, and nothing is recorded. It
/// needs to know the home folder, which holds the private folders.
pub(crate) fn open() -> Option<Arc<UndoStore>> {
    let folder = ocean_providers::default_state_dir()?.join("undo");
    let home = PathBuf::from(std::env::var_os("HOME")?);
    UndoStore::open(&folder, &home, &crate::filesystem::own_folders())
        .inspect_err(|error| tracing::warn!(%error, "what turns change is not recorded"))
        .ok()
}

/// Ends the calls that a stopped daemon left open, then drops old data once a
/// day until `cancel`.
pub(crate) async fn run_upkeep(store: Arc<UndoStore>, cancel: CancellationToken) {
    let recover = || async {
        if let Err(error) = store.recover().await {
            tracing::warn!(%error, "calls that were left open could not be ended");
        }
    };
    let upkeep = async {
        recover().await;
        let mut delay = FIRST_CLEAN;
        loop {
            tokio::time::sleep(delay).await;
            delay = CLEAN_EVERY;
            // What a killed Git had locked at the start can be ended by now.
            recover().await;
            match store.clean(LIMIT).await {
                Ok(bytes) => tracing::info!(bytes, "undo data cleaned"),
                Err(error) => tracing::warn!(%error, "undo data could not be cleaned"),
            }
        }
    };
    tokio::select! {
        () = cancel.cancelled() => {}
        () = upkeep => {}
    }
}

/// Gives calls that have just ended time to be written down.
pub(crate) async fn settle(store: Option<Arc<UndoStore>>) {
    let Some(store) = store else { return };
    if tokio::time::timeout(SETTLE, store.settle()).await.is_err() {
        tracing::warn!("some changes were not written down before shutdown");
    }
}

/// `GET /v1/sessions/{id}/changes`: a
/// [`SessionChanges`](ocean_agent_sdk::undo::SessionChanges).
pub(crate) async fn changes(
    State(state): State<crate::AppState>,
    Path(session): Path<SessionId>,
) -> Answer {
    answer(session, state.runtime.session_changes(session).await)
}

/// `POST /v1/sessions/{id}/undo`: an [`UndoPlan`](ocean_agent_sdk::undo::UndoPlan),
/// carried out when the request has its digest.
pub(crate) async fn undo(
    State(state): State<crate::AppState>,
    Path(session): Path<SessionId>,
    Json(request): Json<UndoRequest>,
) -> Answer {
    // From here on, no queued message of the chat starts before the undo is over.
    let pending = state.session_messages.undo_pending(session);
    let lease = state.runtime.session_operation(session);
    let Ok(lease) = tokio::time::timeout(TURN_END, lease).await else {
        let busy = "this chat is still working; stop it or wait until it is done";
        return refuse(StatusCode::CONFLICT, busy);
    };
    // Goes on when the client hangs up: half an undo helps nobody.
    let work = tokio::spawn(async move {
        let done = state.runtime.undo_with_lease(&lease, &request).await;
        if request.digest.is_some() && matches!(done, Ok(Some(_))) {
            // What the person took back must not go on by itself.
            state.session_messages.rest(session).await;
        }
        // The chat and its queue are free before the person is answered.
        drop(lease);
        drop(pending);
        done
    });
    let done = work.await;
    answer(
        session,
        done.unwrap_or_else(|error| Err(UndoError::from(error).into())),
    )
}

fn answer(session: SessionId, result: Result<Option<impl Serialize>, Refusal>) -> Answer {
    #[derive(Serialize)]
    struct Found<T> {
        ok: bool,
        #[serde(flatten)]
        found: T,
    }
    match result {
        Ok(Some(found)) => (StatusCode::OK, Json(json!(Found { ok: true, found }))),
        Ok(None) => refuse(StatusCode::NOT_FOUND, "session not found"),
        // The cause can hold paths and names of this computer.
        Err(Refusal::Store(UndoError::Failed(why))) => {
            tracing::warn!(%session, %why, "undo failed");
            refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                "that did not work and nothing was written; the daemon's log says why",
            )
        }
        Err(Refusal::Store(UndoError::NoAnswer(silent))) => no_answer(silent),
        Err(why @ Refusal::NotRecorded) => refuse(StatusCode::NOT_FOUND, &why.to_string()),
        Err(why) => refuse(StatusCode::CONFLICT, &why.to_string()),
    }
}

fn refuse(status: StatusCode, error: &str) -> Answer {
    (status, Json(json!({ "ok": false, "error": error })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn an_undo_waits_for_a_turn_that_ends_and_not_for_one_that_works() {
        let state = crate::tests::permission_test_state();
        let session = SessionId::new_v4();
        let undo = || {
            let request = UndoRequest {
                turns: Vec::new(),
                digest: None,
            };
            super::undo(State(state.clone()), Path(session), Json(request))
        };
        let turn = state.runtime.session_operation(session).await;
        assert_eq!(undo().await.0, StatusCode::CONFLICT);
        let pending = || state.session_messages.is_undo_pending(session);
        assert!(!pending(), "a refused undo holds no queue");
        let end = async {
            tokio::time::sleep(TURN_END / 2).await;
            assert!(pending(), "the undo does not hold the queue");
            drop(turn);
        };
        let (answer, ()) = tokio::join!(undo(), end);
        assert_eq!(answer.0, StatusCode::NOT_FOUND, "{:?}", answer.1);
        assert!(!pending(), "the queue is not let go");
    }
}
