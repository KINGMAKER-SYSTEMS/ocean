//! "Waiting for you": the questions of every chat and room, on top of the chat
//! list of a connected device.

use std::collections::HashMap;

use chrono::DateTime;
use gloo_net::http::Request;
use leptos::prelude::*;
use serde::Deserialize;
use wasm_bindgen_futures::spawn_local;

use crate::daemon::{Daemon, PermissionSnapshot, SessionSummary};
use crate::device::in_time;
use crate::helpers::Helper;
use crate::rooms::{Room, Rooms};
use crate::sessions::fmt_relative_time;

/// A form or a choice that waits for a person, from `GET /v1/running`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct OpenForm {
    id: String,
    kind: String,
    chat: Option<String>,
    title: String,
    since_ms: i64,
    /// Only a question of `GET /v1/permissions` has one.
    #[serde(default)]
    tool: Option<String>,
}

/// What `GET /v1/running` says beside the turns that run.
#[derive(Deserialize)]
pub(crate) struct RunningList {
    #[serde(rename = "needs_you")]
    pub(crate) forms: Vec<OpenForm>,
    /// Of all chats. An older Ocean names none.
    #[serde(default)]
    pub(crate) helpers: Vec<Helper>,
}

/// None if Ocean did not say.
pub(crate) async fn running_list(base: &str) -> Option<RunningList> {
    let answer = in_time(Request::get(&format!("{base}/v1/running"))).await?;
    listed(&answer.text().await.ok()?)
}

fn listed(answer: &str) -> Option<RunningList> {
    let mut list: RunningList = serde_json::from_str(answer).ok()?;
    let is_form = |entry: &OpenForm| entry.kind == "question" && entry.tool.is_none();
    list.forms.retain(is_form);
    Some(list)
}

/// Where a question was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskedIn {
    Chat { id: String, title: String },
    Room { key: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WaitingRow {
    id: String,
    /// None if nothing here can show the question.
    asked_in: Option<AskedIn>,
    title: String,
    tool: String,
    detail: String,
    since: String,
}

/// The chats of these questions that the list does not have, as it has only the
/// newest ones.
fn unlisted(waiting: &[PermissionSnapshot], sessions: &[SessionSummary]) -> Vec<String> {
    let chats = waiting.iter().filter(|one| one.room.is_none());
    chats
        .filter_map(|one| one.session_id.clone())
        .filter(|id| !sessions.iter().any(|session| session.id == *id))
        .collect()
}

/// The questions that wait, the oldest first. `titles` are those of chats that are
/// not among the `sessions`.
fn waiting_rows(
    waiting: &[PermissionSnapshot],
    forms: &[OpenForm],
    sessions: &[SessionSummary],
    titles: &HashMap<String, String>,
    rooms: &[Room],
) -> Vec<WaitingRow> {
    let mut rows: Vec<_> = waiting
        .iter()
        .map(|one| {
            let chat = one.session_id.as_ref().map(|id| {
                let summary = sessions.iter().find(|session| session.id == *id);
                let title = summary.map(|session| &session.title).or(titles.get(id));
                let title = title.map(|title| title.trim().to_string());
                AskedIn::Chat {
                    id: id.clone(),
                    title: title_or_none(title.unwrap_or_default()),
                }
            });
            let room = one.room.clone().map(|key| AskedIn::Room { key });
            let asked_in = room.or(chat);
            let title = match &asked_in {
                Some(AskedIn::Chat { title, .. }) => title.clone(),
                Some(AskedIn::Room { key }) => {
                    let room = rooms.iter().find(|room| room.id == *key);
                    format!("#{}", room.map_or(key, |room| &room.name))
                }
                None => "Unknown chat".into(),
            };
            WaitingRow {
                id: one.permission_id.clone(),
                asked_in,
                title,
                tool: one.tool.clone(),
                detail: one.details.first().cloned().unwrap_or_default(),
                since: one.created_at.clone(),
            }
        })
        .collect();
    rows.extend(forms.iter().map(|form| {
        let title = title_or_none(form.title.clone());
        let asked_in = form.chat.clone().map(|id| AskedIn::Chat {
            id,
            title: title.clone(),
        });
        WaitingRow {
            id: form.id.clone(),
            asked_in,
            title,
            tool: String::new(),
            detail: "It asked something and waits for your answer.".into(),
            since: DateTime::from_timestamp_millis(form.since_ms)
                .unwrap_or_default()
                .to_rfc3339(),
        }
    }));
    rows.sort_by(|one, other| one.since.cmp(&other.since));
    rows
}

fn title_or_none(title: String) -> String {
    if title.is_empty() {
        "Untitled chat".into()
    } else {
        title
    }
}

/// A tap leads to the question itself. A row has no Allow, because it does not
/// show everything.
#[component]
pub fn WaitingForYou(daemon: Daemon, rooms: Rooms, on_open: Callback<AskedIn>) -> impl IntoView {
    let device = daemon.device;
    let (waiting, sessions) = (daemon.permission_list, daemon.session_list);
    let forms = daemon.open_forms;
    let titles = RwSignal::new(HashMap::new());
    let rows = Memo::new(move |_| {
        if !device.is_on() {
            return Vec::new();
        }
        let titles = titles.get();
        waiting.with(|waiting| {
            sessions.with(|sessions| {
                rooms.list.with(|rooms| {
                    forms.with(|forms| waiting_rows(waiting, forms, sessions, &titles, rooms))
                })
            })
        })
    });
    Effect::new(move |_| {
        if !device.is_on() {
            return;
        }
        for id in waiting.with(|waiting| sessions.with(|sessions| unlisted(waiting, sessions))) {
            if titles.with_untracked(|titles| titles.contains_key(&id)) {
                continue;
            }
            // Asked once, whatever comes of it.
            titles.update(|titles| {
                titles.insert(id.clone(), String::new());
            });
            let daemon = daemon.clone();
            spawn_local(async move {
                if let Some(title) = daemon.chat_title(&id).await {
                    titles.update(|titles| {
                        titles.insert(id, title);
                    });
                }
            });
        }
    });
    // The names of rooms are loaded with the Rooms page, which may be closed.
    Effect::new(move |_| {
        let unnamed = rows.with(|rows| {
            rows.iter()
                .any(|row| matches!(row.asked_in, Some(AskedIn::Room { .. })))
        });
        if unnamed && !rooms.rooms_loaded.get_untracked() {
            rooms.fetch_rooms_silent();
        }
    });
    view! {
        <Show when=move || !rows.with(Vec::is_empty)>
            <section class="waiting" aria-label="Waiting for you">
                <h3 class="waiting__title">"Waiting for you"</h3>
                <For
                    each=move || rows.get()
                    key=|row| format!("{row:?}")
                    children=move |row| {
                        let asked_in = row.asked_in.clone();
                        view! {
                            <button
                                class="waiting__row"
                                type="button"
                                disabled=asked_in.is_none()
                                on:click=move |_| if let Some(asked_in) = asked_in.clone() {
                                    on_open.run(asked_in);
                                }
                            >
                                <span class="waiting__chat">{row.title}</span>
                                <span class="waiting__since">{fmt_relative_time(&row.since)}</span>
                                <span class="waiting__call">
                                    <span class="waiting__tool">{row.tool}</span>
                                    {row.detail}
                                </span>
                            </button>
                        }
                    }
                />
            </section>
        </Show>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn question(id: &str, session: &str, room: Option<&str>, since: &str) -> PermissionSnapshot {
        serde_json::from_value(json!({
            "permission_id": id,
            "session_id": session,
            "tool": "bash",
            "args": { "command": "cargo test", "timeout": 60 },
            "created_at": since,
            "room": room,
        }))
        .unwrap()
    }

    #[test]
    fn each_row_names_its_chat_or_room_and_the_oldest_is_first() {
        let sessions: Vec<SessionSummary> =
            serde_json::from_value(json!([{ "id": "s1", "title": "Fix the build" }])).unwrap();
        let rooms: Vec<Room> =
            serde_json::from_value(json!([{ "id": "k1", "name": "studio" }])).unwrap();
        let waiting = [
            question("p3", "s9", None, "2026-12-24T10:03:00Z"),
            question("p2", "a1", Some("k1"), "2026-12-24T10:02:00Z"),
            question("p1", "s1", None, "2026-12-24T10:01:00Z"),
        ];
        assert_eq!(unlisted(&waiting, &sessions), ["s9"]);
        let mut titles = HashMap::new();
        let rows = waiting_rows(&waiting, &[], &sessions, &titles, &rooms);
        let shown: Vec<_> = rows.iter().map(|row| row.title.as_str()).collect();
        assert_eq!(shown, ["Fix the build", "#studio", "Untitled chat"]);
        assert_eq!(rows[0].detail, "command: cargo test");
        assert_eq!(rows[1].asked_in, Some(AskedIn::Room { key: "k1".into() }));

        titles.insert("s9".to_string(), "Nightly report".to_string());
        let rows = waiting_rows(&waiting, &[], &sessions, &titles, &rooms);
        assert_eq!(rows[2].title, "Nightly report");

        // The next snapshot has one answered and one new.
        let waiting = [
            question("p4", "s1", None, "2026-12-24T10:04:00Z"),
            question("p2", "a1", Some("k1"), "2026-12-24T10:02:00Z"),
        ];
        let rows = waiting_rows(&waiting, &[], &sessions, &titles, &rooms);
        let ids: Vec<_> = rows.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(ids, ["p2", "p4"]);
    }

    #[test]
    fn a_form_that_waits_stands_among_the_questions() {
        let entry = |id: &str, kind: &str, more: serde_json::Value| {
            let mut entry = json!({
                "id": id, "kind": kind, "chat": "s1", "title": "Plan the trip", "folder": null,
                "since_ms": 1_798_106_520_000_i64, "text": "",
            });
            for (name, value) in more.as_object().unwrap() {
                entry[name] = value.clone();
            }
            entry
        };
        // An older Ocean, which names no helpers.
        let answer = json!({ "ok": true, "running": [], "needs_you": [
            entry("form", "question", json!({})),
            entry("permission", "question", json!({ "tool": "bash" })),
            entry("failed", "failed", json!({})),
            entry("plan", "plan_empty", json!({ "chat": null, "until_ms": 1 })),
        ] });
        let RunningList { forms, helpers } = listed(&answer.to_string()).unwrap();
        assert!(helpers.is_empty() && listed("<html>").is_none());
        // Asked at 10:02.
        let waiting = [
            question("p1", "s1", None, "2026-12-24T10:01:00Z"),
            question("p3", "s1", None, "2026-12-24T10:03:00Z"),
        ];
        let rows = waiting_rows(&waiting, &forms, &[], &HashMap::new(), &[]);
        let ids: Vec<_> = rows.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(ids, ["p1", "form", "p3"]);
        let chat = AskedIn::Chat {
            id: "s1".into(),
            title: "Plan the trip".into(),
        };
        assert_eq!(rows[1].asked_in, Some(chat));
    }
}
