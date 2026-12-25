//! The helpers that the open chat has sent and that are still at work, one line each
//! right below the chat, from `GET /v1/running`.

use std::time::Duration;

use gloo_net::http::Request;
use leptos::prelude::*;
use serde::Deserialize;
use wasm_bindgen_futures::spawn_local;

use crate::daemon::Daemon;
use crate::device::in_time;
use crate::island_dynamic::keep_asking;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Helper {
    pub id: String,
    /// The chat that sent it.
    pub chat: Option<String>,
    pub title: String,
    pub doing: String,
}

/// The answer of `GET /v1/running`. An older daemon names no helpers.
#[derive(Deserialize)]
struct Running {
    #[serde(default)]
    helpers: Vec<Helper>,
}

fn of_chat(helpers: &[Helper], chat: Option<&str>) -> Vec<Helper> {
    let its = |helper: &&Helper| chat.is_some() && helper.chat.as_deref() == chat;
    helpers.iter().filter(its).cloned().collect()
}

impl Daemon {
    /// The last good list stays while no other one comes.
    fn fetch_helpers(&self) {
        if untrack(|| self.device.is_lost()) || !self.device.may_ask() {
            return;
        }
        let url = self.url.get_untracked();
        let url = format!("{}/v1/running", url.trim_end_matches('/'));
        let helpers = self.helpers;
        spawn_local(async move {
            let Some(answer) = in_time(Request::get(&url)).await else {
                return;
            };
            if let Ok(running) = answer.json::<Running>().await {
                helpers.set(running.helpers);
            }
        });
    }
}

#[component]
pub fn Helpers(daemon: Daemon) -> impl IntoView {
    let (device, chat, helpers) = (daemon.device, daemon.session_id, daemon.helpers);
    let stopping = daemon.request_cancellations;
    keep_asking(&daemon, Daemon::fetch_helpers, move || {
        chat.with(Option::is_some).then(|| {
            let on_device = device.news_every(Duration::from_secs(30));
            on_device.unwrap_or(Duration::from_secs(5))
        })
    });
    let its = Memo::new(move |_| {
        chat.with(|chat| helpers.with(|helpers| of_chat(helpers, chat.as_deref())))
    });
    let daemon = StoredValue::new(daemon);
    view! {
        <Show when=move || !its.with(Vec::is_empty)>
            <ul class="helpers" aria-label="Helpers at work">
                <For each=move || its.get() key=|helper| format!("{helper:?}") let:helper>
                    {
                        let title = helper.title;
                        let id = StoredValue::new(helper.id);
                        let is_stopping = move || {
                            id.with_value(|id| stopping.with(|ids| ids.contains(id)))
                        };
                        view! {
                            <li class="helpers__one">
                                <span class="helpers__title" title=title.clone()>{title.clone()}</span>
                                <span class="helpers__doing">"· " {helper.doing}</span>
                                <button
                                    type="button"
                                    aria-label="Stop this helper"
                                    disabled=is_stopping
                                    on:click=move |_| {
                                        let id = id.get_value();
                                        daemon.with_value(|daemon| daemon.cancel_request(id));
                                    }
                                >
                                    "Stop"
                                </button>
                            </li>
                        }
                    }
                </For>
            </ul>
        </Show>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_chat_shows_its_own_helpers() {
        let list = json!({
            "ok": true, "running": [], "needs_you": [],
            "helpers": [
                { "id": "h1", "chat": "c1", "session": "s1", "title": "reader: count",
                  "doing": "uses grep", "since_ms": 1 },
                { "id": "h2", "chat": "c2", "session": "s2", "title": "reader: name them",
                  "doing": "waits to start", "since_ms": 2 },
            ],
        });
        let list: Running = serde_json::from_value(list).unwrap();
        let shown = of_chat(&list.helpers, Some("c1"));
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].title, "reader: count");
        assert_eq!(shown[0].doing, "uses grep");
        assert!(of_chat(&list.helpers, None).is_empty());

        let older: Running = serde_json::from_value(json!({ "running": [] })).unwrap();
        assert!(older.helpers.is_empty());
    }
}
