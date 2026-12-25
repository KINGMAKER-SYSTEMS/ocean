//! A chat goes on by itself when something that it waited for has ended.
//!
//! `ocean-store/src/wakes.rs` says which chat is owed a wake and when. The dispatcher
//! brings it here with a turn slot and the lease of the session. The turn that begins
//! takes the results as any turn does, from [`Jobs`](super::jobs::Jobs), and this
//! module only says why it runs.
//!
//! - Only the chat of a person is woken who sees it (`Client::woken`), on the settings of its last turn: folder,
//!   agent, model and connected device. Nothing is approved with it. A call that needs
//!   a permission waits for the person, as in the turns that he sends.
//! - A chat that somebody stopped rests until somebody writes to it. So does one that
//!   Ocean woke [`MOST_IN_A_ROW`] times without a word from anybody.
//! - A wake that got no answer from its model is tried again, a few times. One that
//!   Ocean cut off is followed by another one: the next daemon does not continue the
//!   turn itself ([`turn_continuation`]).
//! - What a chat is not woken for comes with its next turn.

use chrono::Utc;
use ocean_agent::{RestingChat, SessionOperationLease};
use ocean_agent_sdk::{AgentSessionId, AgentTurnEvent, AgentTurnId, AgentTurnRequest};
use ocean_core::{clients, wake, PromptResponse, RequestId, SessionId, TURN_ORIGIN_ROOM};
use ocean_store::{SessionMessage, Wake};
use serde_json::json;
use tokio::task::spawn_blocking;

use super::{
    jobs::{lists_jobs, result_text},
    session_messages::SessionMessages,
    turn_agent::resolve_turn_agent,
    turn_continuation,
    turn_limiter::TurnPermit,
    AppState,
};

#[cfg(all(test, unix))]
mod tests;

/// `client_type` of a wake. The turn runs as the chat that it arrives in.
const CLIENT: &str = "ocean-wake";
/// How often a chat goes on by itself before somebody has to write to it.
pub(crate) const MOST_IN_A_ROW: usize = 20;
/// How many results are named to people.
const NAMED: usize = 3;

/// Whether a turn that is being admitted is a wake. A name alone does not make one.
pub(crate) fn is_wake(ocean_starts_it: bool, client_type: Option<&str>) -> bool {
    ocean_starts_it && client_type == Some(CLIENT)
}

/// Wake the chat that this lease is for, unless it is to rest. False when the table
/// could not be used, and it is to be tried again.
pub(crate) async fn wake(
    state: AppState,
    permit: TurnPermit,
    lease: SessionOperationLease,
) -> bool {
    let session = lease.session_id();
    let begun = match begin(&state, lease).await {
        Ok(Some(begun)) => begun,
        Ok(None) => return true,
        Err(error) => {
            tracing::warn!(%session, %error, "could not see whether to wake a chat");
            return false;
        }
    };
    let (request, device, lease) = begun;
    match turn_continuation::admit(&state, request, permit, lease, None, device).await {
        Ok(turn_id) => tracing::info!(%session, %turn_id, "woke a chat"),
        // The next try is planned already.
        Err(refusal) => tracing::warn!(%session, refusal, "a chat could not be woken"),
    }
    true
}

type Begun = (AgentTurnRequest, Option<String>, SessionOperationLease);

async fn begin(state: &AppState, lease: SessionOperationLease) -> anyhow::Result<Option<Begun>> {
    let session = lease.session_id();
    let messages = &state.session_messages;
    let stopped = messages.with_store(move |store| store.stopped_at(session));
    let stopped = stopped.await?;
    let runtime = state.runtime.clone();
    let looked = spawn_blocking(move || {
        let chat = match runtime.resting_chat(&lease) {
            Ok(Some(chat)) => may_wake(&chat, stopped).map(|()| chat),
            Ok(None) => Err("there is no chat"),
            Err(error) => {
                tracing::warn!(%error, "a chat that is owed a result is unreadable");
                Err("it is unreadable")
            }
        };
        (chat, lease)
    });
    let (chat, lease) = looked.await?;
    let chat = match chat {
        Ok(chat) => chat,
        Err(reason) => {
            tracing::info!(%session, reason, "a chat is not woken");
            messages.let_rest(session).await?;
            return Ok(None);
        }
    };
    let now = Utc::now().timestamp_millis();
    let wake = messages.with_store(move |store| store.begin_wake(session, now));
    let Some(wake) = wake.await? else {
        return Ok(None);
    };
    let RestingChat {
        turn, cwd, wakes, ..
    } = chat;
    let request = AgentTurnRequest {
        session_id: Some(AgentSessionId(session)),
        prompt: message(&wake, wakes + 1 == MOST_IN_A_ROW),
        cwd,
        client_type: Some(CLIENT.into()),
        exact_model: turn.exact_model.is_some(),
        model_id: turn.exact_model,
        agent: turn.agent,
        require_named_agent: turn.agent_strict,
        ..Default::default()
    };
    Ok(Some((request, turn.device, lease)))
}

/// Whether a chat may go on by itself, or why it may not. `stopped` is when somebody
/// last stopped it.
fn may_wake(chat: &RestingChat, stopped: Option<i64>) -> Result<(), &'static str> {
    let turn = &chat.turn;
    if !clients::client(chat.client_type.as_deref()).woken {
        return Err("no person would see it");
    }
    if turn.origin.as_deref() == Some(TURN_ORIGIN_ROOM) {
        return Err("a room had it last");
    }
    if stopped.is_some_and(|stopped| stopped >= turn.started_ms) {
        return Err("somebody stopped it");
    }
    if chat.wakes >= MOST_IN_A_ROW {
        return Err("it was woken too often in a row");
    }
    let agent = resolve_turn_agent(turn.agent.as_deref(), turn.agent_strict);
    let agent = agent.map_err(|_| "its agent is gone")?;
    if !agent.tool_allowlist.as_deref().is_none_or(lists_jobs) {
        return Err("its agent has no jobs");
    }
    Ok(())
}

/// The message that begins the turn. People see its first line.
fn message(wake: &Wake, is_last: bool) -> String {
    let results = wake.results.iter();
    // The first line about a job is Ocean's own.
    let ended = results.map(|row| result_text(row.result.as_deref().unwrap_or_default()));
    let mut ended = ended.map(|text| text.lines().next().unwrap_or_default().to_owned());
    let mut why = ended.by_ref().take(NAMED).collect::<Vec<_>>().join(" ");
    match ended.count() {
        0 => {}
        more => why.push_str(&format!(" And {more} more.")),
    }
    let mut text = format!(
        "{} {why}\n\nNobody wrote this message, and it approves nothing. What ended is in a \
         note further up. Go on with the work that waited for it. If nothing is left to do, say \
         in a few words how it ended.",
        wake::MARKER
    );
    if wake.again {
        text.push_str(
            "\nAn earlier turn for this was cut off or got no answer, so check what is already \
             done before you repeat it.",
        );
    }
    if is_last {
        text.push_str(&format!(
            "\nOcean has woken this chat {MOST_IN_A_ROW} times in a row and does not do it \
             again before the person writes. Say what is left."
        ));
    } else if wake.open > 0 {
        text.push_str(&format!(
            "\nStill running in the background: {}. You are woken for that too, so do not wait \
             for it.",
            wake.open
        ));
    }
    text
}

/// Show everybody that the turn which has just been announced is a wake.
pub(crate) async fn announce(
    state: &AppState,
    session_id: AgentSessionId,
    turn_id: AgentTurnId,
    prompt: &str,
) {
    if let Some(request) = state.requests.write().await.get_mut(&turn_id.0) {
        request.status.wake = true;
        request.status.message = Some("woken by Ocean".into());
    }
    state.agent_events.emit(AgentTurnEvent::Extension {
        extension: wake::EVENT.into(),
        payload: json!({
            "session_id": session_id,
            "turn_id": turn_id,
            "why": wake::why(prompt),
        }),
        scope: Some(session_id),
    });
}

/// Call this when a turn has ended and still holds its session. One that was stopped
/// leaves the chat at rest. But if Ocean cut off a wake because it stops itself, the
/// next daemon starts another one.
pub(crate) async fn ended(
    state: &AppState,
    session: SessionId,
    turn: RequestId,
    is_wake: bool,
    result: &PromptResponse,
) {
    if result.ok || result.stop_reason != SessionMessage::CANCELLED {
        return;
    }
    let messages = &state.session_messages;
    let saved = match state.shutdown.is_cancelled() {
        true if is_wake => messages.wake_again(session, turn).await,
        true => Ok(()),
        false => messages.let_rest(session).await,
    };
    if let Err(error) = saved {
        tracing::warn!(%session, %error, "a chat may go on by itself after a stop, or not at all");
    }
}

impl SessionMessages {
    /// See [`ocean_store::SessionMessageStore::let_rest`].
    async fn let_rest(&self, session: SessionId) -> anyhow::Result<()> {
        self.with_store(move |store| store.let_rest(session)).await
    }

    /// Ocean stopped during this wake. See [`ocean_store::SessionMessageStore::wake_again`].
    pub(crate) async fn wake_again(
        &self,
        session: SessionId,
        turn: RequestId,
    ) -> anyhow::Result<()> {
        let now = Utc::now().timestamp_millis();
        self.with_store(move |store| store.wake_again(session, turn, now))
            .await
    }
}
