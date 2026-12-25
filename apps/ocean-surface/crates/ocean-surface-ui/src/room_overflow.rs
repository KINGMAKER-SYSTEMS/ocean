//! The room header's single overflow menu (team-platform P4): members, files,
//! share, per-room agent settings, mute, leave, close (DoD 4.3). Secondary
//! actions live here, never as a row of header buttons.

use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::device::Feature;
use crate::room_close::{close_offered, RoomCloseState};
use crate::rooms::{
    fetch_agent_settings, save_agent_settings, RoomAgentSettings, RoomParticipant,
    RoomParticipantKind, Rooms,
};

/// Agent participants of the open room.
fn room_agents(rooms: Rooms) -> Vec<RoomParticipant> {
    rooms
        .open_room
        .get()
        .map(|room| {
            room.participants
                .into_iter()
                .filter(|p| p.kind == RoomParticipantKind::Agent)
                .collect()
        })
        .unwrap_or_default()
}

/// The open room's mute pref, as carried by the room list.
fn room_muted(rooms: Rooms) -> bool {
    let key = rooms.open_key.get();
    rooms.list.with(|list| {
        list.iter()
            .find(|r| Some(&r.id) == key.as_ref())
            .map(|r| r.muted)
            .unwrap_or(false)
    })
}

/// Settings body from the two fields; blanks clear.
pub(crate) fn settings_from_fields(
    instructions: &str,
    model: &str,
    loaded: &RoomAgentSettings,
) -> RoomAgentSettings {
    let clean = |s: &str| Some(s.trim().to_string()).filter(|s| !s.is_empty());
    RoomAgentSettings {
        instructions: clean(instructions),
        model: clean(model),
        schedule: loaded.schedule.clone(),
    }
}

#[component]
pub fn RoomOverflow(
    rooms: Rooms,
    joined: bool,
    on_members: Callback<()>,
    /// Opens the right rail's Files mode (room context files).
    on_files: Callback<()>,
    trigger_ref: NodeRef<leptos::html::Button>,
    /// The close confirmation's state (`RoomsWorkspace`-scoped, so a header
    /// rebuild cannot drop a close in flight). The `Close room…` item only
    /// arms it; the dialog itself is mounted by the workspace.
    close: RoomCloseState,
) -> impl IntoView {
    let open = RwSignal::new(false);
    let settings_open = RwSignal::new(false);
    let manages = move || rooms.device.offers(Feature::ManageRooms);
    let can_share = move || {
        manages() && crate::rooms_workspace::access_allows_sharing(rooms.access.get().as_ref())
    };
    let has_agents = move || manages() && !room_agents(rooms).is_empty();
    // The daemon's member lane, mirrored (`room_close::close_offered`): the
    // item is absent, not disabled, for anyone the daemon would refuse.
    let can_close =
        move || manages() && close_offered(rooms.identity_id.get(), rooms.open_room.get().as_ref());

    view! {
        <div class="room-overflow">
            <button
                class="room-overflow__trigger"
                node_ref=trigger_ref
                type="button"
                aria-label="Room options"
                aria-haspopup="menu"
                aria-expanded=move || open.get().to_string()
                on:click=move |_| open.update(|o| *o = !*o)
            >
                <crate::icons::More />
            </button>
            <Show when=move || open.get()>
                <div class="room-overflow__scrim" on:click=move |_| open.set(false)></div>
                <div
                    class="room-overflow__menu"
                    role="menu"
                    on:keydown=move |ev| {
                        if ev.key() == "Escape" {
                            ev.prevent_default();
                            open.set(false);
                            if let Some(trigger) = trigger_ref.get() {
                                let _ = trigger.focus();
                            }
                        }
                    }
                >
                    <button
                        class="room-overflow__item"
                        role="menuitem"
                        type="button"
                        on:click=move |_| {
                            open.set(false);
                            on_members.run(());
                        }
                    >
                        "Members"
                    </button>
                    // Room context files: the list opens in the right rail
                    // (the same reveal convention as Members); the attach
                    // control itself lives in the composer.
                    <button
                        class="room-overflow__item"
                        role="menuitem"
                        type="button"
                        on:click=move |_| {
                            open.set(false);
                            on_files.run(());
                        }
                    >
                        "Files"
                    </button>
                    {move || can_share().then(|| view! {
                        <button
                            class="room-overflow__item"
                            role="menuitem"
                            type="button"
                            disabled=move || rooms.invite_loading.get()
                            on:click=move |_| {
                                open.set(false);
                                rooms.create_invite();
                            }
                        >
                            "Share"
                        </button>
                    })}
                    {move || has_agents().then(|| view! {
                        <button
                            class="room-overflow__item"
                            role="menuitem"
                            type="button"
                            on:click=move |_| {
                                open.set(false);
                                settings_open.set(true);
                            }
                        >
                            "Agents"
                        </button>
                    })}
                    {move || manages().then(|| {
                        let muted = room_muted(rooms);
                        view! {
                            <button
                                class="room-overflow__item"
                                role="menuitem"
                                type="button"
                                on:click=move |_| {
                                    open.set(false);
                                    crate::room_attention::toggle_mute(rooms, muted);
                                }
                            >
                                {if muted { "Unmute" } else { "Mute" }}
                            </button>
                        }
                    })}
                    {move || (joined && manages()).then(|| view! {
                        <button
                            class="room-overflow__item room-overflow__item--danger"
                            role="menuitem"
                            type="button"
                            on:click=move |_| {
                                open.set(false);
                                rooms.leave_open();
                            }
                        >
                            "Leave"
                        </button>
                    })}
                    // Closing the room for everyone (DoD 4.3). Two doors deep:
                    // this item only ARMS the confirmation; its own button
                    // fires. Last, because it is the one that cannot be undone.
                    {move || can_close().then(|| view! {
                        <button
                            class="room-overflow__item room-overflow__item--danger"
                            role="menuitem"
                            type="button"
                            on:click=move |_| {
                                open.set(false);
                                close.arm();
                            }
                        >
                            "Close room\u{2026}"
                        </button>
                    })}
                </div>
            </Show>
            <Show when=move || settings_open.get()>
                <RoomAgentSettingsPanel rooms=rooms open=settings_open />
            </Show>
        </div>
    }
}

/// Per-room overrides for each agent in the room: an instructions overlay and
/// a model. Local to this Ocean; never federated.
#[component]
fn RoomAgentSettingsPanel(rooms: Rooms, open: RwSignal<bool>) -> impl IntoView {
    let agents = Memo::new(move |_| room_agents(rooms));
    let selected = RwSignal::new(agents.get_untracked().first().map(|agent| agent.id.clone()));
    let instructions = RwSignal::new(String::new());
    let model = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let saving = RwSignal::new(false);
    let saved = RwSignal::new(false);
    let loaded = RwSignal::new(None::<RoomAgentSettings>);

    Effect::new(move |_| {
        let Some(agent) = selected.get() else { return };
        let Some(key) = rooms.open_key.get() else {
            loaded.set(None);
            return;
        };
        let base = rooms.url.get_untracked();
        loaded.set(None);
        instructions.set(String::new());
        model.set(String::new());
        error.set(None);
        saved.set(false);
        spawn_local(async move {
            let result = fetch_agent_settings(&base, &key, &agent).await;
            if selected.get_untracked().as_deref() != Some(agent.as_str())
                || rooms.open_key.get_untracked().as_ref() != Some(&key)
            {
                return;
            }
            match result {
                Ok(settings) => {
                    loaded.set(Some(settings.clone()));
                    instructions.set(settings.instructions.unwrap_or_default());
                    model.set(settings.model.unwrap_or_default());
                }
                Err(e) => error.set(Some(e)),
            }
        });
    });

    let save = move |_| {
        if saving.get_untracked() {
            return;
        }
        let (Some(agent), Some(key)) = (selected.get_untracked(), rooms.open_key.get_untracked())
        else {
            return;
        };
        let base = rooms.url.get_untracked();
        let Some(loaded) = loaded.get_untracked() else {
            return;
        };
        let body = settings_from_fields(
            &instructions.get_untracked(),
            &model.get_untracked(),
            &loaded,
        );
        saving.set(true);
        error.set(None);
        spawn_local(async move {
            let result = save_agent_settings(&base, &key, &agent, &body).await;
            saving.set(false);
            match result {
                Ok(_) => saved.set(true),
                Err(e) => error.set(Some(e)),
            }
        });
    };

    view! {
        <div class="room-agent-settings" role="dialog" aria-label="Agent settings">
            <div class="room-agent-settings__head">
                <div class="room-agent-settings__agents" role="group" aria-label="Agent">
                    <For
                        each=move || agents.get()
                        key=|agent| agent.id.clone()
                        children=move |agent| {
                            let id = agent.id.clone();
                            let pick = agent.id.clone();
                            view! {
                                <button
                                    class="room-agent-settings__agent"
                                    type="button"
                                    aria-pressed=move || {
                                        (selected.get().as_deref() == Some(id.as_str())).to_string()
                                    }
                                    on:click=move |_| selected.set(Some(pick.clone()))
                                >
                                    {agent.display_name.clone()}
                                </button>
                            }
                        }
                    />
                </div>
                <button
                    class="room-agent-settings__close"
                    type="button"
                    aria-label="Close agent settings"
                    on:click=move |_| open.set(false)
                >
                    <crate::icons::Close />
                </button>
            </div>
            <textarea
                class="room-agent-settings__instructions"
                aria-label="Instructions"
                placeholder="Instructions"
                rows="5"
                prop:value=move || instructions.get()
                on:input=move |ev| {
                    instructions.set(event_target_value(&ev));
                    saved.set(false);
                }
            ></textarea>
            <input
                class="room-agent-settings__model"
                type="text"
                aria-label="Model"
                placeholder="Model"
                spellcheck="false"
                prop:value=move || model.get()
                on:input=move |ev| {
                    model.set(event_target_value(&ev));
                    saved.set(false);
                }
            />
            <div class="room-agent-settings__foot">
                {move || error.get().map(|e| view! {
                    <span class="room-agent-settings__error" role="alert">{e}</span>
                })}
                <button
                    class="room-agent-settings__save"
                    type="button"
                    disabled=move || saving.get() || loaded.get().is_none()
                    on:click=save
                >
                    {move || if saved.get() { "Saved" } else { "Save" }}
                </button>
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_save_preserves_schedule_from_wire() {
        let wire = r#"{"instructions":"old","schedule":{"every_minutes":60,"daily_cap":24,"quiet_hours":{"start":22,"end":6}}}"#;
        let loaded: RoomAgentSettings = serde_json::from_str(wire).unwrap();
        let edited = settings_from_fields("new", "fake-ok", &loaded);
        assert_eq!(edited.schedule, loaded.schedule);
        let saved: RoomAgentSettings =
            serde_json::from_value(serde_json::to_value(&edited).unwrap()).unwrap();
        assert_eq!(saved, edited);
        assert_eq!(saved.instructions.as_deref(), Some("new"));
    }

    #[test]
    fn settings_from_fields_trims_and_clears_blanks() {
        assert_eq!(
            settings_from_fields("  be brief ", " glm-5.3 ", &RoomAgentSettings::default()),
            RoomAgentSettings {
                instructions: Some("be brief".into()),
                model: Some("glm-5.3".into()),
                schedule: None,
            }
        );
        assert_eq!(
            settings_from_fields("  ", "", &RoomAgentSettings::default()),
            RoomAgentSettings::default()
        );
    }
}
