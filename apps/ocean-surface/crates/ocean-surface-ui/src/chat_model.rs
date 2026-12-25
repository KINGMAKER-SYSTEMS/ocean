//! The model of the open chat. Each message names the model of the composer, and for
//! most chats that is enough. Two need more:
//!
//! - A chat that stays on its owner's own computers may leave them only when somebody
//!   chooses a hosted model for it. A message that names one is no choice, because the
//!   composer keeps its model when another chat is opened.
//! - A model that was saved for the chat outlives "Default model" in the composer.
//!
//! What the person chose goes to the daemon just before the next message, because it
//! saves nothing about a chat that is at work. If the composer had the refused model
//! all along, a line above the message box offers to let the chat leave.

use gloo_net::http::Request;
use leptos::prelude::*;
use serde_json::{json, Value};
use wasm_bindgen_futures::spawn_local;

use crate::daemon::{AgentEvent, Daemon};
use crate::device::{in_time, within, Feature, ANSWER_TIMEOUT_MS};

/// How a turn ended that would have left the owner's own computers.
const LOCAL_ONLY: &str = "local_only";

/// After its turn a chat is free within a moment. If another client keeps it busy, the
/// message has to wait too.
const TRIES: u32 = 8;
const PAUSE_MS: u32 = 250;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChatModel {
    /// The person chose a model, and the daemon has not heard of it.
    chosen: bool,
    /// The last turn did not run, because the chat stays on its owner's computers.
    refused: bool,
}

impl ChatModel {
    pub(crate) fn chosen() -> Self {
        Self {
            chosen: true,
            refused: false,
        }
    }

    fn hear(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::TurnStarted { .. } => self.refused = false,
            AgentEvent::TurnFinished { stop_reason, .. } => {
                self.refused = stop_reason.as_deref() == Some(LOCAL_ONLY);
            }
            _ => {}
        }
    }
}

/// What the person chose: a model, or the daemon's default, which is this one now.
enum Choice {
    Model(String),
    Default(String),
}

impl Choice {
    /// The model to save for the chat with this config, if that needs one. An older
    /// daemon has no `local_only`.
    fn to_save(&self, config: &Value) -> Option<&str> {
        let leaves = config["local_only"] == true;
        match self {
            Self::Model(model) => leaves.then_some(model),
            Self::Default(model) => {
                (leaves || config["model_source"] == "session").then_some(model)
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Saved {
    /// The chat has what it needs.
    Yes,
    /// It is busy, or nobody answered.
    NotYet,
    Refused(String),
}

/// The settings of one chat in the daemon.
trait Settings {
    async fn read(&self) -> Option<Value>;
    /// The status and the answer.
    async fn choose(&self, model: &str) -> Option<(u16, Value)>;
    async fn pause(&self);
}

struct Chat {
    config_url: String,
}

impl Settings for Chat {
    async fn read(&self) -> Option<Value> {
        in_time(Request::get(&self.config_url))
            .await?
            .json()
            .await
            .ok()
    }

    async fn choose(&self, model: &str) -> Option<(u16, Value)> {
        let body = json!({ "model": model });
        let request = Request::patch(&self.config_url);
        let answer = within(ANSWER_TIMEOUT_MS, request, |request| request.json(&body)).await;
        let answer = answer.ok()?;
        Some((answer.status(), answer.json().await.unwrap_or_default()))
    }

    async fn pause(&self) {
        gloo_timers::future::TimeoutFuture::new(PAUSE_MS).await;
    }
}

async fn save(choice: &Choice, chat: &impl Settings) -> Saved {
    let Some(config) = chat.read().await else {
        return Saved::NotYet;
    };
    let Some(model) = choice.to_save(&config) else {
        return Saved::Yes;
    };
    for _ in 0..TRIES {
        match chat.choose(model).await {
            Some((200, _)) => return Saved::Yes,
            Some((409, _)) => chat.pause().await,
            Some((_, answer)) => {
                let why = answer["error"].as_str().unwrap_or("Ocean did not say why");
                return Saved::Refused(why.to_owned());
            }
            None => return Saved::NotYet,
        }
    }
    Saved::NotYet
}

impl Daemon {
    /// Follow an event of the open chat.
    pub(crate) fn hear_chat_model(&self, event: &AgentEvent) {
        let mut state = self.chat_model.get_untracked();
        state.hear(event);
        if state != self.chat_model.get_untracked() {
            self.chat_model.set(state);
        }
    }

    /// Tell the daemon which model the person chose, if `chat` is open and needs it.
    pub(crate) async fn save_chosen_model(&self, chat: &str) {
        let is_open = || self.session_id.get_untracked().as_deref() == Some(chat);
        if !is_open() || !self.chat_model.get_untracked().chosen {
            return;
        }
        let model = self.model_override.get_untracked();
        let default = || self.default_model.get_untracked().map(Choice::Default);
        let Some(choice) = model.clone().map(Choice::Model).or_else(default) else {
            return;
        };
        let url = self.url.get_untracked();
        let base = url.trim_end_matches('/');
        let config_url = format!("{base}/v1/agent/sessions/{chat}/config");
        let saved = save(&choice, &Chat { config_url }).await;
        if is_open() && self.model_override.get_untracked() == model {
            self.chat_has_model(saved);
        }
    }

    fn chat_has_model(&self, saved: Saved) {
        match saved {
            Saved::Yes => self.chat_model.set(ChatModel::default()),
            Saved::NotYet => {}
            Saved::Refused(why) => {
                self.chat_model.update(|state| state.chosen = false);
                self.status.set(format!("the chat keeps its model: {why}"));
                self.status_detail.set(None);
            }
        }
    }

    /// The person lets the open chat leave their own computers, for the model that the
    /// composer has.
    fn let_chat_leave(&self) {
        let Some(chat) = self.session_id.get_untracked() else {
            return;
        };
        self.chat_model.update(|state| state.chosen = true);
        let daemon = self.clone();
        spawn_local(async move {
            daemon.save_chosen_model(&chat).await;
            if daemon.chat_model.get_untracked().chosen {
                daemon
                    .status
                    .set("it may leave with your next message".into());
                daemon.status_detail.set(None);
            }
        });
    }
}

#[component]
pub fn StaysLocalBar(daemon: Daemon) -> impl IntoView {
    let (state, running, device) = (daemon.chat_model, daemon.streaming, daemon.device);
    let shown = move || {
        state.with(|state| state.refused) && !running.get() && device.offers(Feature::Sending)
    };
    let daemon = StoredValue::new(daemon);
    view! {
        <Show when=shown>
            <div class="turn-waiting" role="status">
                <span class="turn-waiting__text">"This chat stays on your own computers."</span>
                <button
                    class="turn-waiting__button"
                    type="button"
                    on:click=move |_| daemon.with_value(Daemon::let_chat_leave)
                >
                    "Let it leave"
                </button>
            </div>
        </Show>
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use futures_util::FutureExt as _;

    use super::*;

    /// A chat with this config, which is busy for the first requests to change it.
    struct Fake {
        config: Option<Value>,
        busy: Cell<u32>,
        answer: (u16, Value),
        chosen: RefCell<Vec<String>>,
    }

    impl Settings for Fake {
        async fn read(&self) -> Option<Value> {
            self.config.clone()
        }

        async fn choose(&self, model: &str) -> Option<(u16, Value)> {
            if self.busy.get() > 0 {
                return Some((409, json!({ "error": "busy" })));
            }
            self.chosen.borrow_mut().push(model.into());
            Some(self.answer.clone())
        }

        async fn pause(&self) {
            self.busy.set(self.busy.get() - 1);
        }
    }

    fn chat(local_only: bool, model_source: &str) -> Fake {
        Fake {
            config: Some(json!({ "local_only": local_only, "model_source": model_source })),
            busy: Cell::new(0),
            answer: (200, json!({})),
            chosen: RefCell::default(),
        }
    }

    fn saved(choice: Choice, chat: &Fake) -> (Saved, Vec<String>) {
        let saved = save(&choice, chat).now_or_never();
        let saved = saved.expect("the fake never waits");
        (saved, chat.chosen.take())
    }

    fn model() -> Choice {
        Choice::Model("xai/grok-4.7".into())
    }

    fn default() -> Choice {
        Choice::Default("glm/glm-5.4".into())
    }

    #[test]
    fn only_a_chat_that_needs_it_gets_the_model_saved() {
        let grok = || vec!["xai/grok-4.7".to_owned()];
        let glm = || vec!["glm/glm-5.4".to_owned()];
        // Each message names the model, and the next one may name another.
        assert_eq!(saved(model(), &chat(false, "global")), (Saved::Yes, vec![]));
        assert_eq!(
            saved(model(), &chat(false, "session")),
            (Saved::Yes, vec![])
        );
        assert_eq!(saved(model(), &chat(true, "session")), (Saved::Yes, grok()));
        // The message would run on the model that is saved.
        assert_eq!(
            saved(default(), &chat(false, "session")),
            (Saved::Yes, glm())
        );
        assert_eq!(
            saved(default(), &chat(false, "global")),
            (Saved::Yes, vec![])
        );
        assert_eq!(saved(default(), &chat(true, "global")), (Saved::Yes, glm()));
        let older = Fake {
            config: Some(json!({ "model_source": "global" })),
            ..chat(false, "global")
        };
        assert_eq!(saved(model(), &older), (Saved::Yes, vec![]));
    }

    #[test]
    fn a_busy_chat_is_asked_again_and_a_refusal_is_told() {
        let busy = chat(true, "session");
        busy.busy.set(TRIES - 1);
        assert_eq!(saved(model(), &busy).0, Saved::Yes);
        busy.busy.set(TRIES);
        assert_eq!(saved(model(), &busy), (Saved::NotYet, vec![]));
        let silent = Fake {
            config: None,
            ..chat(true, "session")
        };
        assert_eq!(saved(model(), &silent), (Saved::NotYet, vec![]));
        let unknown = Fake {
            answer: (400, json!({ "error": "unknown model" })),
            ..chat(true, "session")
        };
        let refused = Saved::Refused("unknown model".into());
        assert_eq!(saved(model(), &unknown).0, refused);
    }

    #[test]
    fn a_choice_stays_until_the_daemon_has_it_or_the_chat_is_left() {
        let daemon = Daemon::dummy();
        daemon.chat_model.set(ChatModel::chosen());
        daemon.chat_has_model(Saved::NotYet);
        assert_eq!(daemon.chat_model.get_untracked(), ChatModel::chosen());
        daemon.chat_has_model(Saved::Yes);
        assert_eq!(daemon.chat_model.get_untracked(), ChatModel::default());

        daemon.chat_model.set(ChatModel::chosen());
        daemon.chat_has_model(Saved::Refused("unknown model".into()));
        assert!(!daemon.chat_model.get_untracked().chosen);
        let status = daemon.status.get_untracked();
        assert!(status.contains("unknown model"), "{status}");
    }

    #[test]
    fn a_turn_that_would_have_left_offers_the_way_out() {
        let event = |value: Value| serde_json::from_value::<AgentEvent>(value).unwrap();
        let ended = |reason: &str| {
            event(json!({
                "type": "turn_finished", "session_id": "s1", "turn_id": "t1",
                "status": "failed", "error": "refused", "stop_reason": reason,
            }))
        };
        let daemon = Daemon::dummy();
        let refused = || daemon.chat_model.get_untracked().refused;
        daemon.hear_chat_model(&ended("provider_rejected"));
        assert!(!refused());
        daemon.hear_chat_model(&ended(LOCAL_ONLY));
        assert!(refused());
        let started = json!({ "type": "turn_started", "session_id": "s1", "turn_id": "t2" });
        daemon.hear_chat_model(&event(started));
        assert!(!refused());

        // The offer belongs to one chat.
        daemon.hear_chat_model(&ended(LOCAL_ONLY));
        daemon.select_session_state("s2", "Chat".into());
        assert!(!refused());
    }
}
