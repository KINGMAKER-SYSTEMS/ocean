//! A chat goes on by itself when something that it waited for has ended: a job, or a
//! task of one of its helpers (`helpers.rs`).
//!
//! `ocean-store/src/wakes.rs` says which chat is owed a wake and when. The dispatcher
//! brings it here with a turn slot and the lease of the session. The turn that begins
//! takes the results as any turn does, from [`Jobs`](super::jobs::Jobs), and this
//! module only says why it runs. It goes on with the message that waits for them, so
//! what it sends counts in the same chain and a stop finds it.
//!
//! - Only the chat of a person is woken who sees it (`Client::woken`), on the settings of
//!   its last turn: folder, agent, model, thinking level and connected device. Nothing is
//!   approved with it. A call that needs a permission waits for the person, as in the
//!   turns that he sends.
//! - A chat that somebody stopped rests until somebody writes to it. So does one that
//!   Ocean woke [`MOST_IN_A_ROW`] times without a word from anybody.
//! - A wake that got no answer from its model is tried again, a few times. One that
//!   Ocean cut off is followed by another one: the next daemon does not continue the
//!   turn itself ([`turn_continuation`]).
//! - What a chat is not woken for comes with its next turn.
//! - A helper is woken too, for the results of its own helpers and for the answer to a
//!   question (`questions.rs`), with the settings that were saved with its task. Nobody
//!   approves anything there, and it has no next turn: when it cannot go on, its task
//!   ends and its sender hears why. The same holds for a program's message that asked.

use std::sync::Arc;

use chrono::Utc;
use ocean_agent::{RestingChat, SessionOperationLease};
use ocean_agent_sdk::{
    AgentSessionId, AgentTurnEvent, AgentTurnId, AgentTurnRequest, ThinkingLevel,
};
use ocean_core::{clients, wake, PromptResponse, RequestId, SessionId, TURN_ORIGIN_ROOM};
use ocean_store::{SessionMessage, Wake, WakeTurn};
use serde_json::json;
use tokio::task::spawn_blocking;

use super::{
    helpers,
    jobs::{lists_jobs, result_text},
    session_messages::{MessageClaim, Outcome, SavedRequest, SessionMessages, UNKNOWN_OUTCOME},
    turn_agent::resolve_turn_agent,
    turn_continuation,
    turn_limiter::TurnPermit,
    AppState,
};

#[cfg(all(test, unix))]
mod tests;

/// `client_type` of a wake without settings of its own. It runs as the chat that it
/// arrives in.
const CLIENT: &str = "ocean-wake";
/// How often a chat goes on by itself before somebody has to write to it.
pub(crate) const MOST_IN_A_ROW: u32 = 20;
/// How many results are named to people.
const NAMED: usize = 3;

/// Whether a request that Ocean has saved itself is that of a wake.
pub(crate) fn names_one(client_type: Option<&str>) -> bool {
    client_type == Some(CLIENT)
}

/// Whether a turn that is being admitted is a wake, or goes on with one after a wait for
/// its provider. A name alone does not make one.
pub(crate) fn is_wake(
    ocean_starts_it: bool,
    client_type: Option<&str>,
    message: Option<&MessageClaim>,
) -> bool {
    message.is_some_and(MessageClaim::is_wake) || ocean_starts_it && names_one(client_type)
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
    let Begun {
        request,
        device,
        lease,
        claim,
    } = begun;
    let message = claim.as_ref().map(MessageClaim::message_id);
    match turn_continuation::admit(&state, request, permit, lease, claim, device).await {
        Ok(turn_id) => tracing::info!(%session, %turn_id, "woke a chat"),
        // The next try is planned already.
        Err(refusal) => {
            tracing::warn!(%session, refusal, "a chat could not be woken");
            if let Some(message) = message {
                let refused = Outcome::PutBack { cut_off: false };
                state.session_messages.end(message, refused).await;
            }
        }
    }
    true
}

/// A wake that only has to be admitted.
struct Begun {
    request: AgentTurnRequest,
    device: Option<String>,
    lease: SessionOperationLease,
    /// The message that waited, if one did.
    claim: Option<MessageClaim>,
}

async fn begin(state: &AppState, lease: SessionOperationLease) -> anyhow::Result<Option<Begun>> {
    let session = lease.session_id();
    let messages = &state.session_messages;
    let task = messages.with_store(move |store| store.waiting_task(session));
    if let Some(task) = task.await? {
        return begin_task(state, lease, task).await;
    }
    let stopped = messages.with_store(move |store| store.stopped_at(session));
    let stopped = stopped.await?;
    let runtime = state.runtime.clone();
    let looked = spawn_blocking(move || {
        let chat = match runtime.resting_chat(&lease) {
            Ok(Some(mut chat)) => {
                // The last turn can have failed because its model could not serve it. The
                // chat's own one is still there.
                let serves = |model: &String| {
                    runtime.model_is_routable(model)
                        && !(chat.local_only && runtime.runs_elsewhere(model))
                };
                chat.turn.model = chat.turn.model.take().filter(serves);
                may_wake(&chat, stopped).map(|hears_jobs| (chat, hears_jobs))
            }
            Ok(None) => Err("there is no chat"),
            Err(error) => {
                tracing::warn!(%error, "a chat that is owed a result is unreadable");
                Err("it is unreadable")
            }
        };
        (chat, lease)
    });
    let (chat, lease) = looked.await?;
    let (chat, hears_jobs) = match chat {
        Ok(chat) => chat,
        Err(reason) => {
            tracing::info!(%session, reason, "a chat is not woken");
            messages.let_rest(session).await?;
            return Ok(None);
        }
    };
    let turn = WakeTurn {
        id: RequestId::new_v4(),
        task: None,
        hears_jobs,
    };
    let Some(wake) = messages.begin_wake(session, turn).await? else {
        return Ok(None);
    };
    let claim = claim(messages, &wake, turn, None).await;
    let RestingChat { turn, cwd, .. } = chat;
    let thinking_level = turn.thinking_level.as_deref();
    let request = AgentTurnRequest {
        session_id: Some(AgentSessionId(session)),
        prompt: message(&wake, turn.wakes + 1 == MOST_IN_A_ROW),
        cwd,
        client_type: Some(CLIENT.into()),
        exact_model: turn.exact_model.is_some(),
        model_id: turn.exact_model.or(turn.model),
        thinking_level: thinking_level.and_then(ThinkingLevel::from_name),
        agent: turn.agent,
        require_named_agent: turn.agent_strict,
        ..Default::default()
    };
    Ok(Some(Begun {
        request,
        device: turn.device,
        lease,
        claim,
    }))
}

/// The same for a message with settings of its own.
async fn begin_task(
    state: &AppState,
    lease: SessionOperationLease,
    task: SessionMessage,
) -> anyhow::Result<Option<Begun>> {
    let messages = &state.session_messages;
    let id = AgentTurnId(task.id);
    let settings = SavedRequest::read(task.settings.as_deref());
    // On a copy of the database it is not this daemon's to run.
    let Some(settings) = settings.filter(|settings| settings.is_of(&state.runtime)) else {
        messages
            .end(id, Outcome::interrupted(UNKNOWN_OUTCOME))
            .await;
        return Ok(None);
    };
    let is_gone = |device: &str| !state.devices.is_connected(device);
    let request = &settings.request;
    let gone = match resolve_turn_agent(request.agent.as_deref(), request.require_named_agent) {
        Err(reason) => Some(reason),
        Ok(_) if settings.device.as_deref().is_some_and(is_gone) => {
            Some("device_not_connected".into())
        }
        Ok(_) => None,
    };
    if let Some(reason) = gone {
        tracing::warn!(message_id = %id, reason, "a helper cannot go on");
        messages.end(id, Outcome::not_admitted(&reason)).await;
        return Ok(None);
    }
    let turn = WakeTurn {
        id: RequestId::new_v4(),
        task: Some(task.id),
        hears_jobs: false,
    };
    let Some(wake) = messages.begin_wake(lease.session_id(), turn).await? else {
        return Ok(None);
    };
    let claim = claim(messages, &wake, turn, Some(&settings)).await;
    let request = AgentTurnRequest {
        prompt: message(&wake, false),
        create_if_missing: false,
        title: None,
        ..settings.request
    };
    Ok(Some(Begun {
        request,
        device: settings.device,
        lease,
        claim,
    }))
}

async fn claim(
    messages: &Arc<SessionMessages>,
    wake: &Wake,
    turn: WakeTurn,
    task: Option<&SavedRequest>,
) -> Option<MessageClaim> {
    let id = AgentTurnId(wake.message?);
    let turn = AgentTurnId(turn.id);
    Some(messages.claim_wake(id, turn, task).await)
}

/// Whether a chat may go on by itself, or why it may not. If it may, then whether it
/// hears of its jobs. `stopped` is when somebody last stopped it.
fn may_wake(chat: &RestingChat, stopped: Option<i64>) -> Result<bool, &'static str> {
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
    if turn.wakes >= MOST_IN_A_ROW {
        return Err("it was woken too often in a row");
    }
    let agent = resolve_turn_agent(turn.agent.as_deref(), turn.agent_strict);
    let agent = agent.map_err(|_| "its agent is gone")?;
    Ok(agent.tool_allowlist.as_deref().is_none_or(lists_jobs))
}

/// The message that begins the turn. People see its first line.
fn message(wake: &Wake, is_last: bool) -> String {
    let mut ended = wake.results.iter().map(|row| {
        if row.kind != SessionMessage::JOB {
            return helpers::ended_line(row);
        }
        // The first line about a job is Ocean's own.
        let text = result_text(row.result.as_deref().unwrap_or_default());
        text.lines().next().unwrap_or_default().to_owned()
    });
    let mut why = ended.by_ref().take(NAMED).collect::<Vec<_>>().join(" ");
    match ended.count() {
        0 => {}
        more => why.push_str(&format!(" And {more} more.")),
    }
    let mut text = format!(
        "{} {why}\n\nNobody wrote this message, and it approves nothing. The whole of it is in \
         a note further up. Go on with the work that waited for it. If nothing is left to do, \
         say in a few words how it ended.",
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

/// Show everybody that the turn which has just been announced is a wake, and `why` the
/// chat was woken. A turn that goes on with a wake has said that before.
pub(crate) async fn announce(
    state: &AppState,
    session_id: AgentSessionId,
    turn_id: AgentTurnId,
    why: Option<&str>,
) {
    if let Some(request) = state.requests.write().await.get_mut(&turn_id.0) {
        request.status.wake = true;
        request.status.message = Some("woken by Ocean".into());
    }
    let Some(why) = why else { return };
    state.agent_events.emit(AgentTurnEvent::Extension {
        extension: wake::EVENT.into(),
        payload: json!({ "session_id": session_id, "turn_id": turn_id, "why": why }),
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
    async fn begin_wake(&self, session: SessionId, turn: WakeTurn) -> anyhow::Result<Option<Wake>> {
        let now = Utc::now().timestamp_millis();
        self.with_store(move |store| store.begin_wake(session, turn, now))
            .await
    }

    /// The person has taken back what the last turn did, so nothing goes on with it by
    /// itself. The helpers that it sent only read, and their results come with the next
    /// turn.
    pub(crate) async fn rest(self: &Arc<Self>, session: SessionId) {
        self.replace_wait(session).await;
        let now = Utc::now().timestamp_millis();
        let rests = self.with_store(move |store| store.rest(session, now));
        if let Err(error) = rests.await {
            tracing::warn!(%session, %error, "a chat may go on by itself after an undo");
        }
    }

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
