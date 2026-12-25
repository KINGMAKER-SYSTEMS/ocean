//! An agent whose folder was edited stops in every room that approved it. One card
//! shows what changed, and one button brings it back everywhere.

use gloo_net::http::Request;
use leptos::prelude::*;
use serde::Deserialize;
use wasm_bindgen_futures::spawn_local;

use crate::rooms::{encode, Rooms};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct FileChange {
    path: String,
    change: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct RenewalRoom {
    room_id: String,
    room_name: String,
    renewable: bool,
    /// None when the approval is from before Ocean kept the file names.
    changed_files: Option<Vec<FileChange>>,
    added_capabilities: Vec<String>,
    removed_capabilities: Vec<String>,
    dropped_grants: Vec<String>,
}

/// `GET /v1/rooms/agents/{package}/renewal`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Renewal {
    display_name: String,
    rooms: Vec<RenewalRoom>,
}

impl Renewal {
    fn renewable(&self) -> Vec<&RenewalRoom> {
        self.rooms.iter().filter(|room| room.renewable).collect()
    }

    /// What changed since this room approved the agent, one line each.
    fn changes(&self, room_id: &str) -> Vec<String> {
        let Some(room) = self.rooms.iter().find(|room| room.room_id == room_id) else {
            return Vec::new();
        };
        let mut lines = match &room.changed_files {
            None => vec!["Its folder changed. Ocean does not know which files.".into()],
            Some(files) if files.is_empty() => {
                vec!["Its folder is as it was approved.".to_string()]
            }
            Some(files) => files
                .iter()
                .map(|file| format!("{}: {}", file.change, file.path))
                .collect(),
        };
        for (what, tools) in [
            ("Now asks for", &room.added_capabilities),
            ("No longer asks for", &room.removed_capabilities),
            ("Loses here", &room.dropped_grants),
        ] {
            if !tools.is_empty() {
                lines.push(format!("{what}: {}", tools.join(", ")));
            }
        }
        lines
    }
}

fn rooms_line(rooms: &[&RenewalRoom]) -> String {
    let names: Vec<_> = rooms.iter().map(|room| room.room_name.as_str()).collect();
    match names.len() {
        0 => "No room is waiting for it.".into(),
        1 => format!("Waiting in {}.", names[0]),
        n => format!("Waiting in {n} rooms: {}.", names.join(", ")),
    }
}

/// What the person hears after pressing the button.
fn result_text(result: &Result<crate::host::AgentRenewal, String>) -> Option<String> {
    let failed = match result {
        Err(code) => return Some(crate::rooms::consent_error_text(code)),
        Ok(renewal) => match renewal.state.as_str() {
            "declined" => return None,
            "unknown" => {
                return Some("Ocean did not answer. Look again before you try again.".into())
            }
            "applied" => renewal.rooms.iter().filter(|room| !room.renewed),
            _ => {
                let code = renewal.code.as_deref().unwrap_or("refused");
                return Some(crate::rooms::consent_error_text(code));
            }
        },
    };
    let failed: Vec<_> = failed.map(|room| room.room_name.as_str()).collect();
    (!failed.is_empty()).then(|| format!("Still waiting in {}.", failed.join(", ")))
}

#[component]
pub(super) fn AgentRenewal(rooms: Rooms, package_id: String) -> impl IntoView {
    let open = RwSignal::new(false);
    let shown = RwSignal::new(None::<Renewal>);
    let busy = RwSignal::new(false);
    let load = {
        let package_id = package_id.clone();
        move || {
            let base = rooms.url.get_untracked();
            let url = format!(
                "{}/v1/rooms/agents/{}/renewal",
                base.trim_end_matches('/'),
                encode(&package_id)
            );
            spawn_local(async move {
                let answer = match Request::get(&url).send().await {
                    Ok(response) => response.json::<Renewal>().await.ok(),
                    Err(_) => None,
                };
                if answer.is_none() {
                    rooms
                        .status
                        .set("Ocean could not read what changed in the agent.".into());
                }
                shown.set(answer);
            });
        }
    };
    let renew = move |_| {
        let package_id = package_id.clone();
        busy.set(true);
        spawn_local(async move {
            if let Some(result) = crate::host::room_agent_renew(&package_id).await {
                if let Some(text) = result_text(&result) {
                    rooms.status.set(text);
                }
                rooms.fetch_agent_bindings();
            }
            busy.set(false);
        });
    };
    let toggle = move |_| {
        open.update(|open| *open = !*open);
        if open.get_untracked() {
            load();
        }
    };
    view! {
        <button
            class="rooms-workspace__files-add"
            type="button"
            aria-expanded=move || open.get().to_string()
            on:click=toggle
        >
            "What changed"
        </button>
        {move || {
            let renewal = shown.get().filter(|_| open.get())?;
            let here = rooms.open_key.get().unwrap_or_default();
            let waiting = renewal.renewable();
            let count = waiting.len();
            let action = if count == 1 {
                "Approve again".to_string()
            } else {
                format!("Approve again in {count} rooms")
            };
            Some(view! {
                <div class="rooms-workspace__renewal" role="group"
                    aria-label=format!("Changes to {}", renewal.display_name)>
                    {renewal.changes(&here).into_iter().map(|line| view! {
                        <div>{line}</div>
                    }).collect_view()}
                    <div>{rooms_line(&waiting)}</div>
                    {(count > 0).then(|| if crate::host::room_consent_supported() {
                        view! {
                            <button
                                class="rooms-workspace__consent-primary"
                                type="button"
                                disabled=move || busy.get()
                                on:click=renew.clone()
                            >
                                {action}
                            </button>
                        }.into_any()
                    } else {
                        view! {
                            <div>"Approve it in the Ocean app on the computer that runs it."</div>
                        }.into_any()
                    })}
                </div>
            })
        }}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn renewal() -> Renewal {
        let room = |id: &str, renewable: bool, files: serde_json::Value| {
            json!({
                "room_id": id, "room_name": id.to_uppercase(), "agent_member_id": "helper",
                "state": "changed", "renewable": renewable, "changed_files": files,
                "added_capabilities": ["file_issue"], "removed_capabilities": [],
                "kept_grants": ["room_post"], "dropped_grants": ["web_fetch"],
            })
        };
        serde_json::from_value(json!({
            "ok": true, "package_id": "helper", "display_name": "Helper",
            "definition_digest": "sha256:x",
            "rooms": [
                room("a", true, json!([{"path": "agent.toml", "change": "changed"}])),
                room("b", true, json!(null)),
                room("c", false, json!([])),
            ],
        }))
        .unwrap()
    }

    #[test]
    fn the_card_says_what_changed_and_where_the_agent_waits() {
        let renewal = renewal();
        assert_eq!(
            renewal.changes("a"),
            [
                "changed: agent.toml",
                "Now asks for: file_issue",
                "Loses here: web_fetch"
            ]
        );
        assert!(renewal.changes("b")[0].contains("does not know which"));
        assert!(renewal.changes("c")[0].contains("as it was approved"));
        assert!(renewal.changes("elsewhere").is_empty());
        let waiting = renewal.renewable();
        assert_eq!(rooms_line(&waiting), "Waiting in 2 rooms: A, B.");
        assert_eq!(rooms_line(&waiting[..1]), "Waiting in A.");
        assert_eq!(rooms_line(&[]), "No room is waiting for it.");
    }

    #[test]
    fn only_a_room_that_still_waits_is_worth_a_word() {
        let done = |renewed: bool| -> Result<crate::host::AgentRenewal, String> {
            Ok(serde_json::from_value(json!({
                "state": "applied",
                "rooms": [
                    {"room_name": "A", "renewed": true},
                    {"room_name": "B", "renewed": renewed},
                ],
            }))
            .unwrap())
        };
        assert_eq!(result_text(&done(true)), None);
        assert_eq!(result_text(&done(false)).unwrap(), "Still waiting in B.");
        let state = |state: &str| -> Result<crate::host::AgentRenewal, String> {
            Ok(serde_json::from_value(json!({"state": state, "rooms": []})).unwrap())
        };
        assert_eq!(result_text(&state("declined")), None);
        assert!(result_text(&state("unknown")).is_some());
        assert!(result_text(&state("refused")).is_some());
    }
}
