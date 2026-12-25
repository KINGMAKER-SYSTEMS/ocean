//! A chat that waits until a provider can serve it: until when, above the composer,
//! with what a person can do about it. The daemon lets it go on by itself.

use std::future::Future;

use chrono::NaiveDateTime;
use gloo_net::http::Request;
use leptos::prelude::*;
use serde::Deserialize;
use serde_json::{json, Value};
use wasm_bindgen_futures::spawn_local;

use crate::daemon::{AgentEvent, Daemon};
use crate::device::{in_time, Feature};
use crate::room_messages::viewer_time;

/// The daemon's event that a chat waits, or no longer does.
const EXTENSION: &str = "ocean.turn_waiting";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Waiting {
    /// Cancels it, or starts it now.
    message: String,
    /// The turn that stopped.
    turn: String,
    provider: String,
    until_ms: i64,
}

/// What the open chat waits for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnWaiting {
    waiting: Option<Waiting>,
    /// Goes up with every change, so that an answer that was asked for before it
    /// comes too late.
    revision: u64,
}

impl TurnWaiting {
    pub(crate) fn is_on(&self) -> bool {
        self.waiting.is_some()
    }

    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        let waiting = Waiting {
            message: "m1".into(),
            turn: "t1".into(),
            provider: "Claude".into(),
            until_ms: 0,
        };
        Self {
            waiting: Some(waiting),
            revision: 1,
        }
    }

    fn set(&mut self, waiting: Option<Waiting>) {
        self.waiting = waiting;
        self.revision += 1;
    }

    /// Follow an event of the chat. The end of a turn that waits is no failure.
    fn hear(&mut self, mut event: AgentEvent) -> AgentEvent {
        match &mut event {
            AgentEvent::Extension {
                extension, payload, ..
            } if extension == EXTENSION => {
                self.set(serde_json::from_value(payload["waiting"].take()).ok());
            }
            AgentEvent::TurnStarted { .. } => self.set(None),
            AgentEvent::TurnFinished {
                turn_id,
                status,
                error,
                ..
            } if self.waits_after(turn_id) => {
                *status = "waiting".into();
                *error = None;
            }
            _ => {}
        }
        event
    }

    fn waits_after(&self, turn: &str) -> bool {
        self.waiting.as_ref().is_some_and(|it| it.turn == turn)
    }
}

/// The wait of `chat` in the answer of `GET /v1/running`.
fn listed(answer: &Value, chat: &str) -> Option<Waiting> {
    let mut running = answer["running"].as_array()?.iter();
    let own = running.find(|turn| turn["chat"] == chat && !turn["waiting"].is_null())?;
    serde_json::from_value(own["waiting"].clone()).ok()
}

/// `until 14:20`, with the day if that is not `today`.
fn until(at: NaiveDateTime, today: NaiveDateTime) -> String {
    let format = if at.date() == today.date() {
        "until %H:%M"
    } else {
        "until %a %H:%M"
    };
    at.format(format).to_string()
}

/// This moment as the person's clock shows it.
fn local(ms: i64) -> Option<NaiveDateTime> {
    viewer_time(&chrono::DateTime::from_timestamp_millis(ms)?.to_rfc3339())
}

fn sentence(waiting: &Waiting, now_ms: i64) -> String {
    let when = local(waiting.until_ms).zip(local(now_ms));
    let when = when.map(|(at, now)| until(at, now)).unwrap_or_default();
    format!("Waiting for {} {when}", waiting.provider)
}

impl Daemon {
    /// [`TurnWaiting::hear`] of the open chat.
    pub(crate) fn hear_turn_waiting(&self, event: AgentEvent) -> AgentEvent {
        let mut state = self.turn_waiting.get_untracked();
        let revision = state.revision;
        let event = state.hear(event);
        if state.revision != revision {
            self.turn_waiting.set(state);
        }
        event
    }

    /// The person opens another chat.
    pub(crate) fn leave_turn_waiting(&self) {
        self.turn_waiting.update(|state| state.set(None));
    }

    /// Ask once, for a chat that was opened after it began to wait, or whose events
    /// did not come for a while. What is known holds until the answer is there, so
    /// that no queued message goes out meanwhile. An older daemon does not say.
    pub(crate) fn fetch_turn_waiting(&self, chat: &str) {
        let (daemon, chat) = (self.clone(), chat.to_owned());
        spawn_local(async move {
            let url = daemon.running_url();
            let answer = async {
                let answer = in_time(Request::get(&url)).await.filter(|it| it.ok())?;
                answer.json().await.ok()
            };
            daemon.take_turn_waiting(&chat, answer).await;
        });
    }

    async fn take_turn_waiting(&self, chat: &str, answer: impl Future<Output = Option<Value>>) {
        let state = self.turn_waiting;
        let revision = state.get_untracked().revision;
        let Some(answer) = answer.await else {
            return;
        };
        if state.get_untracked().revision == revision {
            state.update(|state| state.set(listed(&answer, chat)));
        }
    }

    fn running_url(&self) -> String {
        let url = self.url.get_untracked();
        format!("{}/v1/running", url.trim_end_matches('/'))
    }

    /// Let the chat that waits go on now, with this model or the one that it has.
    pub(crate) fn go_on(&self, model: Option<&str>) {
        if !untrack(|| self.device.offers(Feature::Sending)) {
            return;
        }
        let Some(waiting) = self.turn_waiting.get_untracked().waiting else {
            return;
        };
        let url = self.url.get_untracked();
        let base = url.trim_end_matches('/');
        let url = format!("{base}/v1/requests/{}/start", waiting.message);
        let body = json!({ "model_id": model });
        let (status, detail) = (self.status, self.status_detail);
        spawn_local(async move {
            let Ok(request) = Request::post(&url).json(&body) else {
                return;
            };
            let told = match request.send().await {
                Ok(answer) if answer.ok() => return,
                Ok(answer) => {
                    let answer: Value = answer.json().await.unwrap_or_default();
                    match answer["error"].as_str() {
                        // The event that says so is on its way.
                        Some("not_waiting") => return,
                        Some("model_unavailable") => "that model is not available",
                        _ => "the chat could not go on",
                    }
                }
                Err(_) => "Ocean does not answer",
            };
            status.set(told.into());
            detail.set(None);
        });
    }
}

#[component]
pub fn TurnWaitingBar(daemon: Daemon) -> impl IntoView {
    let state = daemon.turn_waiting;
    let device = daemon.device;
    let waiting = Memo::new(move |_| state.with(|state| state.waiting.clone()));
    let running = daemon.streaming;
    let shown = move || waiting.get().filter(|_| !running.get());
    let daemon = StoredValue::new(daemon);
    let said = move || shown().map(|waiting| sentence(&waiting, js_sys::Date::now() as i64));
    let cancel = move |_| {
        if let Some(waiting) = waiting.get_untracked() {
            daemon.with_value(|daemon| daemon.cancel_request(waiting.message));
        }
    };
    view! {
        <Show when=move || shown().is_some()>
            <div class="turn-waiting" role="status">
                <span class="turn-waiting__text">{said}</span>
                <Show when=move || device.offers(Feature::Sending)>
                    <button
                        class="turn-waiting__button"
                        type="button"
                        on:click=move |_| daemon.with_value(|daemon| daemon.go_on(None))
                    >
                        "Go on now"
                    </button>
                </Show>
                <button class="turn-waiting__button" type="button" on:click=cancel>
                    "Cancel"
                </button>
            </div>
        </Show>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiting() -> Value {
        json!({
            "message": "m1", "turn": "t1", "provider": "Claude", "model": "claude-opus-5-5",
            "until_ms": 1_766_672_400_000_i64,
        })
    }

    fn event(value: Value) -> AgentEvent {
        serde_json::from_value(value).unwrap()
    }

    fn told(waiting: Value) -> AgentEvent {
        event(json!({
            "type": "extension", "extension": EXTENSION, "scope": "s1",
            "payload": { "session_id": "s1", "waiting": waiting },
        }))
    }

    fn finished(turn: &str) -> AgentEvent {
        event(json!({
            "type": "turn_finished", "session_id": "s1", "turn_id": turn,
            "status": "failed", "error": "usage limit reached",
        }))
    }

    /// The status and the error that the chat shows.
    fn ending(event: AgentEvent) -> (String, Option<String>) {
        match event {
            AgentEvent::TurnFinished { status, error, .. } => (status, error),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_turn_that_waits_did_not_fail_and_the_next_one_ends_the_wait() {
        let mut state = TurnWaiting::default();
        state.hear(told(waiting()));
        assert_eq!(state.waiting.as_ref().unwrap().message, "m1");
        assert_eq!(ending(state.hear(finished("t1"))), ("waiting".into(), None));
        assert_eq!(ending(state.hear(finished("t0"))).0, "failed");

        let started = json!({"type": "turn_started", "session_id": "s1", "turn_id": "t2"});
        state.hear(event(started));
        assert_eq!(state.waiting, None);
        assert_eq!(ending(state.hear(finished("t2"))).0, "failed");

        state.hear(told(waiting()));
        state.hear(told(Value::Null));
        assert_eq!(state.waiting, None);
    }

    #[test]
    fn a_chat_that_is_opened_later_finds_its_own_wait() {
        let answer = json!({ "running": [
            { "chat": "s2", "state": "running" },
            { "chat": "s1", "state": "waiting", "waiting": waiting() },
        ]});
        assert_eq!(listed(&answer, "s1").unwrap().provider, "Claude");
        assert_eq!(listed(&answer, "s2"), None);
        assert_eq!(listed(&json!({ "ok": false }), "s1"), None);
    }

    /// The queue goes out as soon as nothing waits, so a stream that comes back must
    /// not make the wait look over.
    #[test]
    fn a_wait_holds_until_the_daemon_says_that_it_is_over() {
        use futures_util::{future::pending, FutureExt as _};

        let daemon = Daemon::dummy();
        let waits = || daemon.turn_waiting.get_untracked().is_on();
        let running = json!([{ "chat": "s1", "waiting": waiting() }]);
        let asks = |answer| {
            let answer = std::future::ready(answer);
            let taken = daemon.take_turn_waiting("s1", answer).now_or_never();
            taken.expect("the answer is there");
        };
        asks(Some(json!({ "running": running })));
        assert!(waits());

        let asked = daemon.take_turn_waiting("s1", pending());
        assert!(asked.now_or_never().is_none() && waits());
        asks(None);
        assert!(waits());
        asks(Some(json!({ "running": [] })));
        assert!(!waits());

        asks(Some(json!({ "running": running })));
        daemon.leave_turn_waiting();
        assert!(!waits());
    }

    #[test]
    fn the_day_is_named_only_when_it_is_another_one() {
        let at = |ms| local(ms).unwrap();
        let hour = 3_600_000;
        let noon = 1_766_664_000_000;
        assert_eq!(until(at(noon + hour), at(noon)), "until 13:00");
        assert_eq!(until(at(noon + 20 * hour), at(noon)), "until Fri 08:00");
        let waiting: Waiting = serde_json::from_value(waiting()).unwrap();
        assert_eq!(sentence(&waiting, noon), "Waiting for Claude until 14:20");
    }
}
