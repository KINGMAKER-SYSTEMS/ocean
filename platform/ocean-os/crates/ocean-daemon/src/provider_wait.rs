//! A chat that no provider can serve now waits, and goes on by itself.
//!
//! The turn ends, and its message becomes `waiting` with the time when the first of
//! its routes is back (`session_messages.rs`). At that time the dispatcher gives it
//! another turn, which asks the round that nobody answered. The rounds before it
//! are saved in the chat, so nothing of them runs again.
//!
//! - Only a chat whose client can show the wait and stop it does so
//!   ([`Client::waits`]). Every other caller has the refusal and its time at once, and so
//!   has a helper, whose sender then hears that it failed.
//! - A turn with which Ocean woke such a chat (`wakes.rs`) waits like the person's own
//!   turns. Until it goes on or the wait is over, the chat is not woken again.
//! - It goes on early when another chat got an answer on one of the routes, when the
//!   person signed in with another account, or when they say so ([`start`]).
//! - If it is refused again, or its provider is out of reach then, it waits again, at
//!   least a minute and longer each time, but a day in all. A finished round starts the
//!   day over.
//! - A chat of a person takes one of the slots of people when it goes on
//!   (`people.rs`), if the request that waits had shown whose it is.
//! - Whatever else the chat does ends the wait: the next turn has the unfinished work
//!   in its history. A turn of an Ocean that knew nothing of the wait is noticed
//!   when its time comes. The helpers and jobs of the message go on, also when the person
//!   cancels the wait, and then the chat rests until somebody writes to it.
//! - The clock can be set, and it goes on while the computer sleeps. So it is read
//!   every [`LOOK_EVERY`] as long as something waits.
//!
//! [`Client::waits`]: ocean_core::clients::Client::waits

use std::{collections::HashMap, time::Duration};

use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use chrono::Utc;
use ocean_agent::{RestingRoute, RestingRoutes, SessionOperationLease, TurnEnding};
use ocean_agent_sdk::{AgentSessionId, AgentTurnEvent, AgentTurnRequest};
use ocean_core::{clients, PromptRequest, PromptResponse, RequestId, SessionId};
use ocean_store::{SessionMessage, SessionMessageState};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::{
    devices::DeviceCaller,
    model_picker::provider_name,
    session_messages::{lock, MessageClaim, RunningMessage, SavedRequest, LOOKUP_FAILED},
    wakes, AppState,
};

/// Tells the clients of a chat what it waits for, or that it no longer waits.
const EXTENSION: &str = "ocean.turn_waiting";

const LOOK_EVERY: Duration = Duration::from_secs(30);
const MINUTE_MS: i64 = 60 * 1000;
/// The longest that a chat waits for its next finished round. If Ocean does not run
/// when the wait is over, it goes on up to as much later.
const LONGEST_MS: i64 = 24 * 60 * MINUTE_MS;

/// What is saved with a message about its waiting. It stays there while the next
/// turn runs, which may have to wait as well.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Wait {
    /// Each of these can serve the turn, the first one back first.
    routes: Vec<RestingRoute>,
    /// When a turn stopped for the first time since a round was finished.
    since_ms: i64,
    /// When this wait began, and what it takes at least.
    began_ms: i64,
    at_least_ms: i64,
    /// How often it was refused since a round was finished.
    refusals: u32,
    /// The one restart that may resume a message was used up.
    restarted: bool,
    /// The deadline that the message came with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    deadline_ms: Option<i64>,
    /// The turn that stopped had the slot of a person.
    #[serde(default)]
    for_person: bool,
}

impl Wait {
    /// The wait after a turn that finished so many `rounds`, and when it is over.
    /// `None` when that is too late.
    fn next(
        before: Option<&Self>,
        routes: Vec<RestingRoute>,
        rounds: u32,
        restarted: bool,
        deadline_ms: Option<i64>,
        now: i64,
    ) -> Option<(Self, i64)> {
        let back_ms = routes.first()?.until.saturating_mul(1000);
        let refused = before.filter(|_| rounds == 0);
        let refusals = refused.map_or(0, |before| before.refusals + 1);
        let at_least_ms = match refusals {
            0 => 0,
            // As long as a provider that states no time rests.
            again => (MINUTE_MS << (again - 1).min(5)).min(30 * MINUTE_MS),
        };
        let wait = Self {
            routes,
            since_ms: refused.map_or(now, |before| before.since_ms),
            began_ms: now,
            at_least_ms,
            refusals,
            restarted,
            deadline_ms,
            for_person: false,
        };
        let until = back_ms.max(now + at_least_ms);
        (until <= wait.since_ms + LONGEST_MS).then_some((wait, until))
    }

    pub(crate) fn is_restarted(&self) -> bool {
        self.restarted
    }

    pub(crate) fn deadline_ms(&self) -> Option<i64> {
        self.deadline_ms
    }

    /// Whether the turn may go on although its time has not come.
    fn is_over_early(&self, now: i64, rests: impl Fn(&RestingRoute) -> bool) -> bool {
        // The clock was set back, so the time means nothing. A provider that still
        // refuses states a new one.
        now + MINUTE_MS < self.began_ms
            || now >= self.began_ms + self.at_least_ms.max(MINUTE_MS)
                && !self.routes.is_empty()
                && !self.routes.iter().all(rests)
    }
}

fn saved(row: &SessionMessage) -> Option<(SavedRequest, Wait)> {
    let mut saved: SavedRequest = serde_json::from_str(row.body.as_deref()?).ok()?;
    let wait = saved.wait.take()?;
    Some((saved, wait))
}

/// What a client shows of a waiting message.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct Shown {
    /// Stops the message, or starts it now.
    pub(crate) message: RequestId,
    /// The turn that stopped.
    pub(crate) turn: RequestId,
    provider: String,
    pub(crate) model: String,
    pub(crate) until_ms: i64,
}

pub(crate) fn shown(row: &SessionMessage) -> Option<Shown> {
    let (_, wait) = saved(row)?;
    let first = wait.routes.first()?;
    Some(Shown {
        message: row.id,
        turn: row.turn_id,
        provider: provider_name(&first.provider),
        model: first.model.clone(),
        until_ms: row.not_before_ms?,
    })
}

/// A chat that waits now.
pub(crate) struct WaitingChat {
    pub(crate) id: SessionId,
    pub(crate) shown: Shown,
    /// Ocean had woken it when no provider could serve it.
    pub(crate) wake: bool,
}

pub(crate) async fn waiting(state: &AppState) -> anyhow::Result<Vec<WaitingChat>> {
    let rows = state.session_messages.provider_waits().await?;
    let chat = |row: &SessionMessage| {
        Some(WaitingChat {
            id: row.to_session?,
            shown: shown(row)?,
            wake: row.woken,
        })
    };
    Ok(rows.iter().filter_map(chat).collect())
}

fn tell(state: &AppState, session_id: SessionId, waiting: Option<&Shown>) {
    state.agent_events.emit(AgentTurnEvent::Extension {
        extension: EXTENSION.into(),
        payload: json!({ "session_id": session_id, "waiting": waiting }),
        scope: Some(AgentSessionId(session_id)),
    });
}

/// The request of a turn that may have to wait.
pub(crate) struct Draft {
    request: AgentTurnRequest,
    device: Option<String>,
    tools: Option<Vec<String>>,
    local_only: bool,
    message: Option<RequestId>,
    before: Option<Wait>,
    restarted: bool,
    for_person: bool,
    is_wake: bool,
}

impl Draft {
    /// `None` for the turns of programs and helpers.
    pub(crate) fn of(
        request: &AgentTurnRequest,
        message: Option<&MessageClaim>,
        device: Option<&DeviceCaller>,
        for_person: bool,
        is_wake: bool,
    ) -> Option<Self> {
        let name = request.client_type.as_deref();
        let sender = clients::client(name);
        // Whoever only calls itself a wake must not become one by waiting.
        if !sender.waits && !sender.wakes || wakes::names_one(name) != is_wake {
            return None;
        }
        let before = message.and_then(MessageClaim::wait);
        Some(Self {
            request: AgentTurnRequest {
                message_id: None,
                decision_token: None,
                client_context: None,
                images: None,
                // The chat has it.
                title: None,
                ..request.clone()
            },
            device: device.map(|device| device.id.clone()),
            tools: message.and_then(|message| message.saved_tools()),
            local_only: message.is_some_and(MessageClaim::local_only),
            message: message.map(|message| message.message_id().0),
            restarted: message.is_some_and(MessageClaim::is_restarted)
                || before.is_some_and(|before| before.restarted),
            for_person: for_person || before.is_some_and(|before| before.for_person),
            is_wake,
            before: before.cloned(),
        })
    }

    /// The turn as it was admitted. Its request reads `prompt`, without what Ocean
    /// puts around it.
    pub(crate) fn admitted(
        self,
        admitted: &PromptRequest,
        prompt: &str,
        cancel: Option<CancellationToken>,
    ) -> Waiter {
        let request = AgentTurnRequest {
            session_id: admitted.session_id.map(AgentSessionId),
            create_if_missing: false,
            prompt: prompt.to_owned(),
            project_command: None,
            cwd: admitted.cwd.clone(),
            client_type: admitted.client_type.clone(),
            ..self.request
        };
        let draft = Self { request, ..self };
        Waiter {
            draft,
            turn: admitted.request_id.unwrap_or_default(),
            cancel: cancel.unwrap_or_default(),
        }
    }
}

/// A running turn that waits if nothing can serve it.
pub(crate) struct Waiter {
    draft: Draft,
    turn: RequestId,
    cancel: CancellationToken,
}

impl Waiter {
    /// The row of the message once its turn ended with `result`.
    fn row(
        self,
        routes: Vec<RestingRoute>,
        result: &PromptResponse,
        config_dir: String,
        deadline_ms: Option<i64>,
    ) -> Option<SessionMessage> {
        let now = Utc::now().timestamp_millis();
        let Draft {
            mut request,
            device,
            tools,
            local_only,
            message,
            before,
            restarted,
            for_person,
            is_wake,
        } = self.draft;
        request.max_turns = Some(ocean_agent::rounds_left(
            request.max_turns,
            result.model_rounds,
        )?);
        let rounds = result.model_rounds;
        let (mut wait, until) =
            Wait::next(before.as_ref(), routes, rounds, restarted, deadline_ms, now)?;
        wait.for_person = for_person;
        let body = SavedRequest {
            config_dir,
            device,
            tools,
            helper: false,
            about: None,
            local_only,
            request,
            wait: Some(wait),
        };
        let client = body.request.client_type.clone();
        let started_ms = now - i64::try_from(result.wall_ms).unwrap_or_default();
        Some(SessionMessage {
            from_label: client.unwrap_or_default(),
            state: SessionMessageState::Waiting,
            reason: Some(SessionMessage::PROVIDER_LIMIT.into()),
            turn_id: self.turn,
            started_ms: Some(started_ms),
            deadline_ms: deadline_ms.into_iter().chain([until + LONGEST_MS]).min(),
            not_before_ms: Some(until),
            woken: is_wake,
            body: Some(serde_json::to_string(&body).expect("turn request serializes")),
            ..SessionMessage::new(message.unwrap_or(self.turn), result.session_id, started_ms)
        })
    }
}

/// Let the message of a turn that ended wait, if a limit is all that stopped it. Call
/// it before clients hear of the end.
pub(crate) async fn begin(
    state: &AppState,
    lease: &SessionOperationLease,
    waiter: Option<Waiter>,
    resting: &RestingRoutes,
    result: &PromptResponse,
    mut message: Option<&mut RunningMessage>,
) {
    let resting = resting.get();
    if let Some(message) = &mut message {
        let first = resting.limits.first();
        let at_ms = first.map(|first| first.until.saturating_mul(1000));
        message.free_again_ms = at_ms.filter(|at| *at > Utc::now().timestamp_millis());
    }
    let routes = resting.into_waits();
    let Some(session_id) = result.session_id.filter(|_| !routes.is_empty()) else {
        return;
    };
    let Some(waiter) = waiter.filter(|waiter| !waiter.cancel.is_cancelled()) else {
        return;
    };
    let messages = &state.session_messages;
    let deadline_ms = match waiter.draft.message {
        Some(id) => match messages.deadline(id).await {
            Ok(deadline_ms) => deadline_ms,
            Err(error) => {
                tracing::warn!(message_id = %id, %error, "could not read a message that is to wait");
                return;
            }
        },
        None => None,
    };
    let cancel = waiter.cancel.clone();
    let config_dir = super::session_messages::config_dir(&state.runtime);
    let Some(row) = waiter.row(routes, result, config_dir, deadline_ms) else {
        return;
    };
    let (id, shown) = (row.id, shown(&row));
    if !messages.wait_for_provider(row, message).await {
        return;
    }
    state.runtime.goes_on_later(lease);
    if let Some(shown) = shown {
        begun(state, session_id, shown);
    }
    if cancel.is_cancelled() {
        // The person stopped the turn while this was saved.
        if let Err(error) = messages.stop_wait(id).await {
            tracing::warn!(message_id = %id, %error, "a stopped chat goes on by itself");
        }
    }
}

/// Tell the clients at once. The dispatcher tells them what comes after it, also if
/// the wait is over before it looks.
pub(crate) fn begun(state: &AppState, session_id: SessionId, shown: Shown) {
    let mut told = lock(&state.session_messages.told);
    tell(state, session_id, Some(&shown));
    told.insert(session_id, shown);
}

/// What may go on now, and when to look again.
#[derive(Default)]
pub(crate) struct Due {
    /// Each with whether it takes the slot of a person.
    pub(crate) ready: Vec<((RequestId, SessionId), bool)>,
    pub(crate) next_ms: Option<i64>,
}

/// For the dispatcher: look at what waits, and tell the clients what has changed.
pub(crate) async fn look(state: &AppState) -> anyhow::Result<Due> {
    let messages = &state.session_messages;
    // What is told after this may be newer than the rows.
    let before = lock(&messages.told).clone();
    let rows = messages.provider_waits().await?;
    let chat = |row: &SessionMessage| Some((row.to_session?, shown(row)?));
    let waiting: HashMap<_, _> = rows.iter().filter_map(chat).collect();
    let mut ended = std::mem::take(&mut *lock(&messages.waited_before));
    ended.retain(|(session_id, _)| !waiting.contains_key(session_id));
    {
        let mut told = lock(&messages.told);
        told.retain(|session_id, shown| {
            let over = before.get(session_id) == Some(shown) && !waiting.contains_key(session_id);
            if over {
                tell(state, *session_id, None);
                ended.push((*session_id, shown.clone()));
            }
            !over
        });
        for (session_id, shown) in waiting {
            if told.get(&session_id) != Some(&shown) {
                tell(state, session_id, Some(&shown));
                told.insert(session_id, shown);
            }
        }
    }
    for (session_id, shown) in ended {
        tokio::spawn(tell_the_hooks(state.clone(), session_id, shown));
    }
    if rows.is_empty() {
        return Ok(Due::default());
    }
    let now = Utc::now().timestamp_millis();
    let next = rows.iter().filter_map(|row| row.not_before_ms);
    let next_ms = next
        .filter(|at| *at > now)
        .chain([now + LOOK_EVERY.as_millis() as i64])
        .min();
    let state = state.clone();
    // It reads the logins and what is known about them.
    let ready = tokio::task::spawn_blocking(move || {
        rows.iter()
            .filter(|row| is_due(&state, row, now))
            .filter_map(|row| {
                let for_person = saved(row).is_some_and(|(_, wait)| wait.for_person);
                Some(((row.id, row.to_session?), for_person))
            })
            .collect()
    });
    Ok(Due {
        ready: ready.await?,
        next_ms,
    })
}

/// Tell the hooks of a chat that no longer waits how it ended, if no turn goes on with
/// it.
async fn tell_the_hooks(state: AppState, session_id: SessionId, shown: Shown) {
    let row = state.session_messages.row(shown.message).await;
    let Some(row) = row.ok().flatten() else {
        return;
    };
    let outcome = match (row.state, row.reason.as_deref()) {
        // It still waits for its helpers, and nobody goes on with this turn.
        (SessionMessageState::Waiting, _) if row.waits_for_provider() => return,
        (
            SessionMessageState::Waiting,
            Some(SessionMessage::CANCELLED | SessionMessage::REPLACED),
        )
        | (SessionMessageState::Cancelled, _) => TurnEnding::Cancelled,
        (
            SessionMessageState::Waiting
            | SessionMessageState::Failed
            | SessionMessageState::Interrupted,
            Some(_),
        ) => TurnEnding::Failed,
        _ => return,
    };
    // A turn that has the chat now has an end of its own.
    let Ok(lease) = state.runtime.session_operation_soon(session_id).await else {
        return;
    };
    let runtime = state.runtime.clone();
    let tell = move || runtime.stopped_waiting(&lease, shown.turn, outcome);
    if let Err(error) = tokio::task::spawn_blocking(tell).await {
        tracing::warn!(%session_id, %error, "the hooks did not hear that a chat no longer waits");
    }
}

fn is_due(state: &AppState, row: &SessionMessage, now: i64) -> bool {
    if row.not_before_ms.is_none_or(|start| start <= now) {
        return true;
    }
    // What cannot be read or belongs to a device that is gone ends where it starts.
    let Some((saved, wait)) = saved(row) else {
        return true;
    };
    let gone = |id: &String| state.devices.connected(id).is_none();
    saved.device.as_ref().is_some_and(gone)
        || wait.is_over_early(now, |route| state.runtime.route_rests(route))
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Start {
    /// Go on with this model.
    model_id: Option<String>,
}

type Reply = (StatusCode, Json<Value>);

/// `POST /v1/requests/{id}/start`: let a waiting turn go on now, by its id or that of
/// its message.
pub(crate) async fn start(
    State(state): State<AppState>,
    Path(id): Path<RequestId>,
    Json(Start { model_id }): Json<Start>,
) -> Reply {
    let refuse = |status, error: &str| (status, Json(json!({ "ok": false, "error": error })));
    let failed = |error: anyhow::Error| {
        tracing::warn!(request_id = %id, %error, "could not start a waiting turn");
        refuse(StatusCode::SERVICE_UNAVAILABLE, LOOKUP_FAILED)
    };
    let claimed = match state.session_messages.claim_provider_wait(id).await {
        Ok(claimed) => claimed,
        Err(error) => return failed(error),
    };
    let claimed = claimed.and_then(|(row, admission)| Some((saved(&row)?, row, admission)));
    let Some(((mut saved, mut wait), row, _admission)) = claimed else {
        return refuse(StatusCode::NOT_FOUND, "not_waiting");
    };
    if let Some(model) = model_id {
        let runtime = state.runtime.clone();
        let name = model.clone();
        let known = tokio::task::spawn_blocking(move || runtime.model_is_routable(&name));
        if !known.await.unwrap_or(false) {
            return refuse(StatusCode::BAD_REQUEST, "model_unavailable");
        }
        (saved.request.model_id, saved.request.role) = (Some(model), None);
        // The refusals were another model's.
        wait.refusals = 0;
    }
    saved.wait = Some(wait);
    let body = serde_json::to_string(&saved).expect("turn request serializes");
    let now = Utc::now().timestamp_millis();
    match state.session_messages.change_wait(row.id, body, now).await {
        Ok(true) => (
            StatusCode::ACCEPTED,
            Json(json!({ "ok": true, "request_id": row.id, "session_id": row.to_session })),
        ),
        Ok(false) => refuse(StatusCode::NOT_FOUND, "not_waiting"),
        Err(error) => failed(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000;

    fn route(until_ms: i64) -> RestingRoute {
        RestingRoute {
            provider: "glm".into(),
            model: "glm-5.4".into(),
            until: until_ms / 1000,
        }
    }

    fn next(before: Option<&Wait>, back_ms: i64, rounds: u32, now: i64) -> Option<(Wait, i64)> {
        Wait::next(before, vec![route(back_ms)], rounds, false, None, now)
    }

    /// A provider that names a moment and refuses then would be asked without end.
    #[test]
    fn every_refusal_makes_the_next_wait_longer_until_a_day_is_over() {
        let (mut wait, until) = next(None, NOW + 5000, 3, NOW).unwrap();
        assert_eq!(until, NOW + 5000);
        let mut now = until;
        let mut minutes = Vec::new();
        while let Some((longer, until)) = next(Some(&wait), now + 1000, 0, now) {
            minutes.push((until - now) / MINUTE_MS);
            (wait, now) = (longer, until);
        }
        assert_eq!(minutes[..7], [1, 2, 4, 8, 16, 30, 30]);
        assert!((NOW + LONGEST_MS - 30 * MINUTE_MS..=NOW + LONGEST_MS).contains(&now));

        // A finished round starts over.
        let (fresh, until) = next(Some(&wait), now + 1000, 1, now).unwrap();
        assert_eq!((fresh.since_ms, fresh.refusals), (now, 0));
        assert_eq!(until, now + 1000);
    }

    /// Ocean itself would start it after the wait, and then it would pass for a wake.
    #[test]
    fn a_turn_that_only_calls_itself_a_wake_does_not_wait_and_neither_does_a_helper() {
        let waits = |client: &str, is_wake| {
            let request = AgentTurnRequest {
                client_type: Some(client.into()),
                ..Default::default()
            };
            Draft::of(&request, None, None, false, is_wake).is_some()
        };
        assert!(waits("tui", false) && waits("ocean-wake", true));
        assert!(!waits("ocean-wake", false));
        assert!(!waits(clients::HELPER, false) && !waits(clients::HELPER, true));
    }

    /// The day that a wait lasts at most must not outlive the time that the sender gave.
    #[test]
    fn a_deadline_of_the_message_holds_while_it_waits_and_is_kept() {
        let row = |deadline_ms: Option<i64>, back_ms: i64| {
            let request = json!({ "prompt": "work", "cwd": "/w", "client_type": "tui" });
            let draft = Draft {
                request: serde_json::from_value(request).unwrap(),
                device: None,
                tools: None,
                local_only: false,
                message: None,
                before: None,
                restarted: false,
                for_person: true,
                is_wake: false,
            };
            let waiter = Waiter {
                draft,
                turn: RequestId::new_v4(),
                cancel: CancellationToken::new(),
            };
            let result = crate::turn_failure(RequestId::nil(), SessionId::nil(), "refused");
            let row = waiter.row(vec![route(back_ms)], &result, "/c".into(), deadline_ms);
            let row = row.unwrap();
            let kept = saved(&row).unwrap().1.deadline_ms;
            (row.not_before_ms.unwrap(), row.deadline_ms.unwrap(), kept)
        };
        let now = Utc::now().timestamp_millis() / 1000 * 1000;
        let until = now + 60 * MINUTE_MS;
        let soon = now + 10 * MINUTE_MS;
        assert_eq!(row(Some(soon), until), (until, soon, Some(soon)));
        let late = until + 2 * LONGEST_MS;
        assert_eq!(
            row(Some(late), until),
            (until, until + LONGEST_MS, Some(late))
        );
        assert_eq!(row(None, until), (until, until + LONGEST_MS, None));
    }

    #[test]
    fn a_limit_a_day_away_is_waited_for_and_a_later_one_is_not() {
        assert!(next(None, NOW + LONGEST_MS, 0, NOW).is_some());
        assert!(next(None, NOW + LONGEST_MS + 1000, 0, NOW).is_none());
    }

    #[test]
    fn it_goes_on_early_when_a_route_is_back_or_the_clock_was_set_back() {
        let (wait, _) = next(None, NOW + 60 * MINUTE_MS, 0, NOW).unwrap();
        let early = |now, rests| wait.is_over_early(now, |_| rests);
        assert!(!early(NOW + 10 * MINUTE_MS, true));
        assert!(early(NOW + 10 * MINUTE_MS, false));
        // The refusal was only just told.
        assert!(!early(NOW + 1000, false));
        // A clock that was corrected a little is no news.
        assert!(!early(NOW - 5000, true));
        assert!(early(NOW - 180 * MINUTE_MS, true));
    }
}
