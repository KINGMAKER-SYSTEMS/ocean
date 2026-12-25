//! What the room keeps for its agents: the summary, and the notes that members
//! pin. A pinned note stands in the prompt of every agent that reads the room.

use gloo_net::http::Request;
use leptos::prelude::*;
use serde::Deserialize;
use serde_json::{json, Value};
use wasm_bindgen_futures::spawn_local;

use super::access::local_store_write_gate;
use crate::device::Feature;
use crate::rooms::{encode, RoomMessageKind, Rooms};

const SUMMARY_ID: &str = "room-summary";

/// One artifact of the room, as far as this list shows it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Note {
    id: String,
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    state: String,
    version: u64,
    #[serde(default)]
    pinned: bool,
    /// Only the summary has one: the newest message it covers.
    #[serde(default)]
    covers_seq: Option<u64>,
}

/// The summary, then the other notes with the pinned ones first. Dropped ones are
/// gone for everybody.
fn arranged(body: &Value) -> Option<(Option<Note>, Vec<Note>)> {
    let notes: Vec<Note> = serde_json::from_value(body.get("artifacts")?.clone()).ok()?;
    let (mut summaries, mut notes): (Vec<_>, Vec<_>) = notes
        .into_iter()
        .filter(|note| note.state != "dropped")
        .partition(|note| note.id == SUMMARY_ID);
    notes.sort_by_key(|note| !note.pinned);
    Some((summaries.pop(), notes))
}

/// What the answer of the daemon means for the person who pressed the button.
/// None when there is nothing to say, because the list shows it.
fn answer_text(status: u16, body: &Value) -> Option<String> {
    let text = match body.get("code").and_then(Value::as_str) {
        Some("unchanged") => "Nothing new to add.",
        Some("no_messages") => "There is nothing to summarize yet.",
        Some("empty_summary" | "summary_provider_error" | "summary_timeout") => {
            "The model wrote no summary. The one before stays."
        }
        Some("at_capacity") => "Ocean is busy. Try again in a moment.",
        Some("artifact_version_conflict") => "Somebody changed this note just now. Try again.",
        _ if (200..300).contains(&status) => return None,
        _ => "Ocean could not save this.",
    };
    Some(text.to_string())
}

#[derive(Clone, Copy)]
struct Notes {
    rooms: Rooms,
    summary: RwSignal<Option<Note>>,
    notes: RwSignal<Vec<Note>>,
    /// False until the open room has answered, so nothing claims that it is empty.
    loaded: RwSignal<bool>,
    busy: RwSignal<bool>,
    status: RwSignal<Option<String>>,
}

impl Notes {
    fn url(&self, key: &str, rest: &str) -> String {
        let base = self.rooms.url.get_untracked();
        format!(
            "{}/v1/rooms/persistent/{}/{rest}",
            base.trim_end_matches('/'),
            encode(key)
        )
    }

    fn fetch(self) {
        let Some(key) = self.rooms.open_key.get_untracked() else {
            return;
        };
        let generation = self.rooms.generation_snapshot();
        let url = self.url(&key, "artifacts");
        spawn_local(async move {
            let Ok(response) = Request::get(&url).send().await else {
                return;
            };
            let body = response.json::<Value>().await.unwrap_or_default();
            if !self.rooms.room_is_current(generation, &key) {
                return;
            }
            if let Some((summary, notes)) = arranged(&body) {
                self.summary.set(summary);
                self.notes.set(notes);
                self.loaded.set(true);
            }
        });
    }

    /// Send these one after the other, as long as each succeeds, and show the list
    /// as it is then.
    fn send(self, requests: Vec<(String, Value)>, done: impl FnOnce() + 'static) {
        let Some(key) = self.rooms.open_key.get_untracked() else {
            return;
        };
        let generation = self.rooms.generation_snapshot();
        self.busy.set(true);
        self.status.set(None);
        spawn_local(async move {
            let mut said = None;
            for (rest, body) in requests {
                let url = self.url(&key, &rest);
                let sent = match Request::post(&url).json(&body) {
                    Ok(request) => request.send().await.ok(),
                    Err(_) => None,
                };
                let (ok, body) = match sent {
                    Some(response) => (
                        response.status(),
                        response.json::<Value>().await.unwrap_or_default(),
                    ),
                    None => (0, Value::Null),
                };
                said = answer_text(ok, &body);
                if !(200..300).contains(&ok) {
                    break;
                }
            }
            if !self.rooms.room_is_current(generation, &key) {
                return;
            }
            self.busy.set(false);
            if said.is_none() {
                done();
            }
            self.status.set(said);
            self.fetch();
        });
    }

    fn author(&self) -> String {
        self.rooms.identity_id.get_untracked().trim().to_string()
    }

    fn pin(self, note: &Note) {
        let change = json!({
            "expected_version": note.version,
            "pinned": !note.pinned,
            "author_id": self.author(),
        });
        self.send(
            vec![(format!("artifacts/{}/amend", encode(&note.id)), change)],
            || {},
        );
    }
}

/// The notes part of the room details.
#[component]
pub(super) fn NotesSection(rooms: Rooms) -> impl IntoView {
    let state = Notes {
        rooms,
        summary: RwSignal::new(None),
        notes: RwSignal::new(Vec::new()),
        loaded: RwSignal::new(false),
        busy: RwSignal::new(false),
        status: RwSignal::new(None),
    };
    // Every change of a note, also one by Ocean or another member, leaves a System
    // line in the room.
    let newest_line = Memo::new(move |_| {
        rooms.transcript.with(|rows| {
            let mut lines = rows.iter().rev();
            lines
                .find(|row| matches!(row.kind, RoomMessageKind::System))
                .map(|row| row.seq)
        })
    });
    Effect::new(move |_| {
        newest_line.track();
        state.fetch();
    });
    let locked = move || {
        state.busy.get()
            || !local_store_write_gate(rooms.access.get().as_ref())
            || rooms.identity_id.with(|id| id.trim().is_empty())
    };

    // A connected device reads what stands here.
    let manages = move || rooms.device.offers(Feature::ManageRooms);

    let title = RwSignal::new(String::new());
    let words = RwSignal::new(String::new());
    let add = move |_| {
        let (title_now, body) = (title.get_untracked(), words.get_untracked());
        let id = format!("note-{:x}", js_sys::Date::now() as u64);
        let pin = json!({
            "expected_version": 1,
            "pinned": true,
            "author_id": state.author(),
        });
        let note = json!({
            "id": id,
            "kind": "note",
            "title": title_now.trim(),
            "body": body.trim(),
            "author_id": state.author(),
        });
        let requests = vec![
            ("artifacts".to_string(), note),
            (format!("artifacts/{id}/amend"), pin),
        ];
        state.send(requests, move || {
            title.set(String::new());
            words.set(String::new());
        });
    };

    view! {
        <div class="rooms-workspace__right-section-title">"Summary"</div>
        <div class="rooms-workspace__notes">
            {move || {
                let summary = state.summary.get();
                let action = if summary.is_some() { "Update" } else { "Write" };
                let missing = state.loaded.get() && summary.is_none() && !manages();
                view! {
                    {missing.then(|| view! {
                        <div class="rooms-workspace__files-line">"There is none yet."</div>
                    })}
                    {summary.map(|summary| view! {
                        <details class="rooms-workspace__note">
                            <summary>
                                {match summary.covers_seq {
                                    Some(seq) => format!("Up to message #{seq}"),
                                    None => "What was said".to_string(),
                                }}
                            </summary>
                            <div class="rooms-workspace__note-body">{summary.body}</div>
                        </details>
                    })}
                    {manages().then(|| view! {
                        <button
                            class="rooms-workspace__files-add"
                            type="button"
                            disabled=locked
                            on:click=move |_| state.send(
                                vec![(
                                    "summarize".to_string(),
                                    json!({ "requested_by": state.author() }),
                                )],
                                || {},
                            )
                        >
                            {format!("{action} summary")}
                        </button>
                    })}
                }
            }}
        </div>
        <div class="rooms-workspace__right-section-title">"Notes for agents"</div>
        <div class="rooms-workspace__notes">
            {move || (state.loaded.get() && state.notes.with(Vec::is_empty)).then(|| view! {
                <div class="rooms-workspace__files-line">
                    {if manages() {
                        "What you pin here, every agent in the room reads."
                    } else {
                        "There are none yet."
                    }}
                </div>
            })}
            {move || state.notes.get().into_iter().map(|note| {
                let shown = note.clone();
                view! {
                    <details class="rooms-workspace__note">
                        <summary>{shown.title}</summary>
                        <div class="rooms-workspace__note-body">{shown.body}</div>
                        {manages().then(|| view! {
                            <button
                                class="rooms-workspace__files-add"
                                type="button"
                                disabled=locked
                                on:click=move |_| state.pin(&note)
                            >
                                {if shown.pinned { "Unpin" } else { "Pin" }}
                            </button>
                        })}
                    </details>
                }
            }).collect_view()}
            <Show when=manages>
                <input
                    class="rooms-workspace__note-field"
                    type="text"
                    aria-label="Title of the new note"
                    placeholder="New note"
                    prop:value=move || title.get()
                    on:input=move |ev| title.set(event_target_value(&ev))
                />
                <textarea
                    class="rooms-workspace__note-field"
                    rows="3"
                    aria-label="Text of the new note"
                    prop:value=move || words.get()
                    on:input=move |ev| words.set(event_target_value(&ev))
                ></textarea>
                <button
                    class="rooms-workspace__files-add"
                    type="button"
                    disabled=move || locked() || title.with(|title| title.trim().is_empty())
                    on:click=add
                >
                    "Pin note"
                </button>
            </Show>
            {move || state.status.get().map(|text| view! {
                <div class="rooms-workspace__files-line" role="status">{text}</div>
            })}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_notes_stand_first_and_the_summary_by_itself() {
        let note = |id: &str, state: &str, pinned: bool| {
            json!({"id": id, "kind": "note", "title": id, "body": "b", "state": state,
                "version": 1, "pinned": pinned})
        };
        let mut summary = note(SUMMARY_ID, "open", false);
        summary["covers_seq"] = json!(9);
        let body = json!({"ok": true, "artifacts": [
            note("loose", "open", false),
            summary,
            note("gone", "dropped", true),
            note("rules", "done", true),
        ]});
        let (summary, notes) = arranged(&body).unwrap();
        assert_eq!(summary.unwrap().covers_seq, Some(9));
        let ids: Vec<_> = notes.iter().map(|note| note.id.as_str()).collect();
        assert_eq!(ids, ["rules", "loose"]);

        // A daemon from before notes could be pinned.
        let old = json!({"artifacts": [{"id": "n", "title": "n", "version": 2}]});
        assert!(!arranged(&old).unwrap().1[0].pinned);
        assert_eq!(arranged(&json!({"ok": false})), None);
    }

    #[test]
    fn the_answer_says_only_what_the_list_does_not_show() {
        assert_eq!(answer_text(200, &json!({"summarized": true})), None);
        assert_eq!(answer_text(201, &json!({"ok": true})), None);
        for (status, code, part) in [
            (200, "unchanged", "Nothing new"),
            (504, "summary_timeout", "stays"),
            (429, "at_capacity", "busy"),
            (409, "artifact_version_conflict", "Somebody changed"),
            (403, "forged_artifact_author", "could not save"),
        ] {
            let text = answer_text(status, &json!({ "code": code })).unwrap();
            assert!(text.contains(part), "{code}: {text}");
        }
        assert!(answer_text(0, &Value::Null).is_some());
    }
}
