//! The helpers that the open chat has sent and that are still at work, one line each
//! right below the chat. `Daemon::fetch_attention` keeps the list.

use leptos::prelude::*;
use serde::Deserialize;

use crate::daemon::Daemon;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Helper {
    pub id: String,
    /// The chat that sent it.
    pub chat: Option<String>,
    pub title: String,
    pub doing: String,
}

fn of_chat(helpers: &[Helper], chat: Option<&str>) -> Vec<Helper> {
    let its = |helper: &&Helper| chat.is_some() && helper.chat.as_deref() == chat;
    helpers.iter().filter(its).cloned().collect()
}

#[component]
pub fn Helpers(daemon: Daemon) -> impl IntoView {
    let (chat, helpers) = (daemon.session_id, daemon.helpers);
    let stopping = daemon.request_cancellations;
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
        let list = json!([
            { "id": "h1", "chat": "c1", "session": "s1", "title": "reader: count",
              "doing": "uses grep", "since_ms": 1 },
            { "id": "h2", "chat": "c2", "session": "s2", "title": "reader: name them",
              "doing": "waits to start", "since_ms": 2 },
        ]);
        let list: Vec<Helper> = serde_json::from_value(list).unwrap();
        let shown = of_chat(&list, Some("c1"));
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].title, "reader: count");
        assert_eq!(shown[0].doing, "uses grep");
        assert!(of_chat(&list, None).is_empty());
    }
}
