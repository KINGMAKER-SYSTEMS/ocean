//! Room agent consent and explicit invocation (ocean-private #65).
//!
//! The consent sheet renders a native-frozen preview; binding rows get one
//! overflow with Review/Revoke; the message action rail gets one invoke
//! trigger. Every privileged step is brokered by the native shell through
//! `crate::host`, so browser hosts render bindings but never emulate consent.
//! Menus reuse the room header's `.room-overflow__*` styles.

use leptos::prelude::*;

use super::format::avatar_identity_class;
use crate::device::Feature;
use crate::rooms::{
    AgentSummary, ConsentActivation, InvocationState, RoomAgentBinding, RoomAgentRun, RoomMessage,
    Rooms,
};

/// One radio group per sheet; the sheet mounts once (`mod.rs`).
const CONSENT_ACTIVATION_GROUP: &str = "rooms-workspace-consent-activation";

/// `sha256:` plus the first 12 hex digits; the full digest stays in the title.
fn short_digest(digest: &str) -> String {
    match digest.strip_prefix("sha256:") {
        Some(hex) if hex.len() > 12 => format!("sha256:{}", &hex[..12]),
        _ => digest.to_string(),
    }
}

fn invocation_label(state: &InvocationState) -> &'static str {
    match state {
        InvocationState::Pending => "sending",
        InvocationState::Acknowledged { .. } => "queued",
        InvocationState::Refused(_) => "refused",
        InvocationState::Unknown => "unknown",
    }
}

/// Invoke-menu status: an acknowledged invocation shows its matched run's
/// live state; without exactly one matched run it keeps the acknowledged
/// label.
fn invoke_menu_label(state: &InvocationState, run: Option<&RoomAgentRun>) -> String {
    match (state, run) {
        (InvocationState::Acknowledged { .. }, Some(run)) => {
            crate::room_work_card::state_label(&run.state)
        }
        _ => invocation_label(state).to_string(),
    }
}

/// Hover text for an invoke-menu status: the readable refusal reason, the
/// same text the composer status line shows when the refusal arrives.
fn invoke_menu_title(state: &InvocationState) -> Option<String> {
    match state {
        InvocationState::Refused(code) => Some(crate::rooms::invocation_error_text(code)),
        _ => None,
    }
}

/// Binding for a roster member, matched on the daemon agent member id.
fn binding_for(bindings: &[RoomAgentBinding], member_id: &str) -> Option<RoomAgentBinding> {
    bindings
        .iter()
        .find(|b| b.agent_member_id == member_id)
        .cloned()
}

/// Picker entries: agents not already in the room. Local participants carry
/// the agent folder name, but federated rosters project daemon member ids, so
/// agents with a live (non-revoked) binding are hidden by package id too.
/// Unresolvable folders stay listed (rendered disabled) so the operator can
/// see why they are missing.
fn addable_agents(
    available: Vec<AgentSummary>,
    present: &[String],
    bindings: &[RoomAgentBinding],
) -> Vec<AgentSummary> {
    available
        .into_iter()
        .filter(|agent| {
            !present.contains(&agent.name)
                && !bindings
                    .iter()
                    .any(|b| b.status != "revoked" && b.agent_package_id == agent.name)
        })
        .collect()
}

/// Agent picker: one ghost trigger, one select. Selecting registers (or
/// adds) the agent; native hosts then open the consent sheet.
#[component]
pub(super) fn AddAgentPicker(rooms: Rooms) -> impl IntoView {
    let open = RwSignal::new(false);
    view! {
        <button
            class="rooms-workspace__addagent"
            type="button"
            title="Add an agent participant"
            aria-controls="rooms-workspace-agent-picker"
            aria-expanded=move || open.get().to_string()
            on:click=move |_| open.update(|v| *v = !*v)
        >
            "+ agent"
        </button>
        {move || {
            open.get().then(|| view! {
                <div id="rooms-workspace-agent-picker" class="rooms-workspace__addagent-picker">
                    <select
                        class="rooms-workspace__addagent-select"
                        aria-label="Choose an agent to add"
                        on:change=move |ev| {
                            let val = event_target_value(&ev);
                            if !val.is_empty() {
                                rooms.add_agent(val);
                                open.set(false);
                            }
                        }
                    >
                        <option value="" selected=true>"-- pick an agent --"</option>
                        <For
                            each=move || {
                                let present: Vec<String> = rooms
                                    .open_room
                                    .get()
                                    .map(|r| r.participants.into_iter().map(|p| p.id).collect())
                                    .unwrap_or_default();
                                addable_agents(
                                    rooms.available_agents.get(),
                                    &present,
                                    &rooms.agent_bindings.get(),
                                )
                            }
                            key=|agent: &AgentSummary| agent.name.clone()
                            children=move |agent: AgentSummary| {
                                let v = agent.name.clone();
                                view! {
                                    <option value=v disabled=agent.error.is_some()>{agent.name}</option>
                                }
                            }
                        />
                    </select>
                </div>
            })
        }}
    }
}

/// Frozen native consent: name, digest, requested capabilities, the
/// activation radios (daemon default pre-selected; the one policy the page
/// chooses), one primary action and a dismiss. Absent unless the native
/// shell froze a preview.
#[component]
pub(super) fn ConsentSheet(rooms: Rooms) -> impl IntoView {
    move || {
        let draft = rooms.consent.get()?;
        let preview = draft.preview.clone();
        let busy = draft.busy;
        let chosen = draft.activation;
        let editable = draft.activation_editable();
        let initials = preview
            .display_name
            .chars()
            .take(2)
            .collect::<String>()
            .to_uppercase();
        let action = if preview.mode == "reauthorize" {
            "Reauthorize"
        } else {
            "Authorize"
        };
        let caps = preview.requested_capabilities.clone();
        let grantables = draft.grantable_capabilities();
        let consumed_reason = draft.consumed_reason.clone();
        let consumed = consumed_reason.is_some();
        let review_package = preview.package_id.clone();
        let primary_label = if consumed { "Review again" } else { action };
        Some(view! {
            <div class="rooms-workspace__consent" role="group" aria-label=format!("{action} {}", preview.display_name)>
                <div class="rooms-workspace__consent-head">
                    <span class=format!(
                        "rooms-workspace__member-avatar {}",
                        avatar_identity_class(&preview.agent_member_id)
                    )>{initials}</span>
                    <span class="rooms-workspace__consent-name">{preview.display_name.clone()}</span>
                    <button
                        class="rooms-workspace__right-close"
                        type="button"
                        aria-label="Dismiss"
                        disabled=busy
                        on:click=move |_| rooms.dismiss_consent()
                    >
                        <svg viewBox="0 0 16 16" width="14" height="14"
                            fill="none" stroke="currentColor" stroke-width="1.6"
                            stroke-linecap="round">
                            <path d="M3 3l10 10M13 3L3 13"/>
                        </svg>
                    </button>
                </div>
                <code class="rooms-workspace__consent-digest" title=preview.definition_digest.clone()>
                    {short_digest(&preview.definition_digest)}
                </code>
                {(!caps.is_empty()).then(|| view! {
                    <div class="rooms-workspace__consent-caps" role="list" aria-label="Capabilities">
                        {caps.into_iter().map(|cap| view! {
                            <span class="rooms-workspace__consent-cap" role="listitem">{cap}</span>
                        }).collect_view()}
                    </div>
                })}
                {(!preview.package_preview.device_action_grants.is_empty()).then(|| view! {
                    <div class="rooms-workspace__consent-caps" aria-label="Eligible device actions">
                        "Eligible device actions (not grants): "
                        {preview.package_preview.device_action_grants.join(", ")}
                    </div>
                })}
                <fieldset class="rooms-workspace__consent-activation" disabled=!editable>
                    <legend class="rooms-workspace__consent-activation-legend">"Activation"</legend>
                    {ConsentActivation::ALL.into_iter().map(|activation| view! {
                        <label class="rooms-workspace__consent-activation-option">
                            <input
                                type="radio"
                                name=CONSENT_ACTIVATION_GROUP
                                value=activation.wire()
                                checked=activation == chosen
                                on:change=move |_| rooms.set_consent_activation(activation)
                            />
                            <span class="rooms-workspace__consent-activation-label">{activation.label()}</span>
                            <span class="rooms-workspace__consent-activation-note">{activation.consequence()}</span>
                        </label>
                    }).collect_view()}
                </fieldset>
                {(!grantables.is_empty()).then(|| view! {
                    <fieldset class="rooms-workspace__consent-grants" disabled=!editable>
                        <legend class="rooms-workspace__consent-grants-legend">"Grants"</legend>
                        {grantables.into_iter().map(|cap| {
                            let (checked, ok, t) = (draft.capability_grants.contains(&cap), draft.can_toggle_capability_grant(&cap), cap.clone());
                            view! {
                                <label class="rooms-workspace__consent-grants-option">
                                    <input type="checkbox" value=cap.clone() prop:checked=checked disabled=!ok
                                        on:change=move |_| rooms.toggle_consent_capability_grant(t.clone()) />
                                    <span class="rooms-workspace__consent-grants-label">{cap}</span>
                                </label>
                            }
                        }).collect_view()}
                    </fieldset>
                })}
                {consumed_reason.map(|r| view! { <div class="rooms-workspace__consent-error" role="alert">{r}</div> })}
                <button
                    class="rooms-workspace__consent-primary"
                    type="button"
                    disabled=busy
                    on:click=move |_| {
                        if consumed { rooms.review_agent(review_package.clone()); } else { rooms.authorize_consent(); }
                    }
                >
                    {primary_label}
                </button>
            </div>
        })
    }
}

/// Compact attribution independent of consent bindings (including older local agents).
#[component]
pub(super) fn AgentOwnerAttribution(rooms: Rooms, member_id: String) -> impl IntoView {
    move || {
        let owners = rooms.agent_owners.get();
        let owner = owners.iter().find(|owner| owner.agent_id == member_id)?;
        // Local roster names must never leak into the federated member projection.
        let name = match rooms.access.get() {
            Some(access) if access.state == crate::rooms::RoomAccessState::Local => rooms
                .open_room
                .get()
                .and_then(|room| {
                    room.participants
                        .into_iter()
                        .find(|p| p.id == owner.owner_id)
                })
                .map(|p| p.display_name),
            Some(access) => access
                .members
                .iter()
                .find(|member| member.member_id == owner.owner_id)
                .map(|member| member.display_name.clone()),
            None => None,
        };
        Some(owner_attribution_view(owner, name.as_deref()))
    }
}

fn owner_attribution_view(
    owner: &crate::rooms::RoomAgentOwner,
    name: Option<&str>,
) -> impl IntoView {
    view! {
        <span class="rooms-workspace__member-binding">{owner_attribution_label(owner, name)}</span>
    }
}

fn owner_attribution_label(owner: &crate::rooms::RoomAgentOwner, name: Option<&str>) -> String {
    let presence = if owner.owner_present {
        "in room"
    } else {
        "not in room"
    };
    format!("Owner: {} · {presence}", name.unwrap_or(&owner.owner_id))
}

fn unbound_local_agent_review(
    access: Option<&crate::rooms::RoomAccessProjection>,
    open_room: Option<&crate::rooms::Room>,
    agent_owners: &[crate::rooms::RoomAgentOwner],
    member_id: &str,
) -> Option<(String, String, bool)> {
    if access?.state != crate::rooms::RoomAccessState::Local {
        return None;
    }
    let p = open_room?
        .participants
        .iter()
        .find(|p| p.id == member_id && p.kind == crate::rooms::RoomParticipantKind::Agent)?;
    let name = if p.display_name.is_empty() {
        &p.id
    } else {
        &p.display_name
    };
    Some((
        p.id.clone(),
        name.to_string(),
        !agent_owners.iter().any(|o| o.agent_id == p.id),
    ))
}

fn unbound_agent_menu(rooms: Rooms, open: RwSignal<bool>, member_id: &str) -> Option<AnyView> {
    if !crate::host::room_consent_supported() {
        return None;
    }
    let owners = rooms.agent_owners.get();
    let (pkg, name, bootstrap) = unbound_local_agent_review(
        rooms.access.get().as_ref(),
        rooms.open_room.get().as_ref(),
        &owners,
        member_id,
    )?;
    Some(view! {
        <span class="room-overflow">
            <button class="room-overflow__trigger" type="button" aria-label=format!("{name} options")
                aria-haspopup="menu" aria-expanded=move || open.get().to_string()
                on:click=move |_| open.update(|v| *v = !*v)><crate::icons::More /></button>
            {move || open.get().then(|| {
                let pkg = pkg.clone();
                view! {
                    <div class="room-overflow__menu" role="menu">
                        <button class="room-overflow__item" type="button" role="menuitem" on:click=move |_| {
                            open.set(false);
                            if bootstrap { rooms.add_agent(pkg.clone()); } else { rooms.review_agent(pkg.clone()); }
                        }>"Review"</button>
                    </div>
                }
            })}
        </span>
    }.into_any())
}

/// Binding status on every host; only native hosts expose Review and Revoke.
#[component]
pub(super) fn AgentBindingMenu(rooms: Rooms, member_id: String) -> impl IntoView {
    let open = RwSignal::new(false);
    move || {
        let Some(binding) = binding_for(&rooms.agent_bindings.get(), &member_id) else {
            return unbound_agent_menu(rooms, open, &member_id);
        };
        let status = binding.status.clone();
        let review_package = binding.agent_package_id.clone();
        let revoke_binding = binding.clone();
        let revocable = status != "revoked";
        Some(view! {
            <span class="rooms-workspace__member-binding">{binding_label(&binding)}</span>
            {(binding.state == "changed").then(|| view! {
                <super::renewal::AgentRenewal rooms=rooms package_id=binding.agent_package_id.clone() />
            })}
            {(!binding.device_action_grants.is_empty()).then(|| view! {
                <span class="rooms-workspace__member-binding" aria-label="Held device action grants">
                    {format!("Device grants: {}", binding.device_action_grants.join(", "))}
                </span>
            })}
            {crate::host::room_consent_supported().then(|| view! {
            <span class="room-overflow">
                <button
                    class="room-overflow__trigger"
                    type="button"
                    aria-label=format!("{} options", binding.display_name)
                    aria-haspopup="menu"
                    aria-expanded=move || open.get().to_string()
                    on:click=move |_| open.update(|v| *v = !*v)
                >
                    <crate::icons::More />
                </button>
                {move || open.get().then(|| {
                    let review_package = review_package.clone();
                    let revoke_binding = revoke_binding.clone();
                    view! {
                        <div class="room-overflow__menu" role="menu">
                            <button
                                class="room-overflow__item"
                                type="button"
                                role="menuitem"
                                on:click=move |_| {
                                    open.set(false);
                                    rooms.review_agent(review_package.clone());
                                }
                            >
                                "Review"
                            </button>
                            {revocable.then(|| view! {
                                <button
                                    class="room-overflow__item room-overflow__item--danger"
                                    type="button"
                                    role="menuitem"
                                    on:click=move |_| {
                                        open.set(false);
                                        rooms.revoke_agent(revoke_binding.clone());
                                    }
                                >
                                    "Revoke"
                                </button>
                            })}
                        </div>
                    }
                })}
            </span>
            })}
        }.into_any())
    }
}

/// What a member should know of this agent: what keeps it from answering now, else
/// what was approved.
fn binding_label(binding: &RoomAgentBinding) -> &'static str {
    match binding.state.as_str() {
        "folder_missing" => "No folder on this computer",
        "folder_unreadable" => "Its folder has a mistake",
        "changed" => "Changed, needs approval",
        "model_unavailable" => "Its model is not available",
        _ => binding_status_label(&binding.status),
    }
}

fn binding_status_label(status: &str) -> &'static str {
    match status {
        "suspended" => "Paused",
        "stale" => "Review needed",
        "revoked" => "Access removed",
        "active" => "Authorized",
        _ => "Unavailable",
    }
}

/// Explicit invocation from a committed message the authoritative caller
/// authored. One trigger; active agents and their invocation state inside.
#[component]
pub(super) fn InvokeMenu(rooms: Rooms, message: RoomMessage) -> impl IntoView {
    let open = RwSignal::new(false);
    let message_seq = message.seq;
    move || {
        if !rooms.device.offers(Feature::ManageRooms) {
            return None;
        }
        let caller = crate::rooms::invoke_caller(
            rooms.access.get().as_ref(),
            rooms.open_room.get().as_ref(),
            rooms.identity_id.get(),
        )?;
        if !crate::rooms::message_invocable(&message, &caller) {
            return None;
        }
        let agents = crate::rooms::invocable_bindings(&rooms.agent_bindings.get());
        if agents.is_empty() {
            return None;
        }
        Some(view! {
            <span class="room-overflow">
                <button
                    class="rooms-workspace__thread-toggle rooms-workspace__invoke-trigger"
                    type="button"
                    aria-label=format!("Invoke an agent on message {message_seq}")
                    aria-haspopup="menu"
                    aria-expanded=move || open.get().to_string()
                    on:click=move |_| open.update(|v| *v = !*v)
                >
                    <crate::icons::Robot />
                </button>
                {move || open.get().then(|| {
                    let invocations = rooms.invocations.get();
                    view! {
                        <div class="room-overflow__menu" role="menu">
                            {agents.iter().map(|agent| {
                                let state = invocations
                                    .iter()
                                    .find(|i| i.agent_member_id == agent.agent_member_id && i.message_seq == message_seq)
                                    .map(|i| {
                                        let run = rooms.invocation_run(&i.agent_member_id, message_seq);
                                        (invoke_menu_label(&i.state, run.as_ref()), invoke_menu_title(&i.state))
                                    });
                                let invoked = state.is_some();
                                let agent_id = agent.agent_member_id.clone();
                                let name = if agent.display_name.is_empty() {
                                    agent.agent_member_id.clone()
                                } else {
                                    agent.display_name.clone()
                                };
                                view! {
                                    <button
                                        class="room-overflow__item"
                                        type="button"
                                        role="menuitem"
                                        disabled=invoked
                                        on:click=move |_| {
                                            open.set(false);
                                            rooms.invoke_agent(agent_id.clone(), message_seq);
                                        }
                                    >
                                        {name}
                                        {state.map(|(label, title)| view! {
                                            <span class="rooms-workspace__member-binding" title=title>{label}</span>
                                        })}
                                    </button>
                                }
                            }).collect_view()}
                        </div>
                    }
                })}
            </span>
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_attribution_renders_presence_and_escapes_names() {
        let mut owner = crate::rooms::RoomAgentOwner {
            agent_id: "researcher".into(),
            owner_id: "alice".into(),
            owner_present: true,
        };
        let html = owner_attribution_label(&owner, Some("<Alice>")).to_html();
        assert!(html.contains("Owner: &lt;Alice&gt; · in room"));
        owner.owner_present = false;
        let html = owner_attribution_label(&owner, None).to_html();
        assert!(html.contains("Owner: alice · not in room"));
    }

    #[test]
    fn binding_labels_distinguish_paused_review_and_removed_access() {
        assert_eq!(binding_status_label("active"), "Authorized");
        assert_eq!(binding_status_label("suspended"), "Paused");
        assert_eq!(binding_status_label("stale"), "Review needed");
        assert_eq!(binding_status_label("revoked"), "Access removed");
        assert_eq!(binding_status_label("future-status"), "Unavailable");
        let label = |state: &str| {
            let binding: RoomAgentBinding = serde_json::from_value(serde_json::json!({
                "agent_member_id": "a", "agent_package_id": "a", "status": "active",
                "state": state,
            }))
            .unwrap();
            binding_label(&binding)
        };
        assert_eq!(label("ready"), "Authorized");
        assert_eq!(label(""), "Authorized", "an older daemon sends no state");
        assert_eq!(label("folder_missing"), "No folder on this computer");
        assert_eq!(label("changed"), "Changed, needs approval");
    }

    #[test]
    fn consent_digest_is_shortened_and_bindings_match_member_ids() {
        assert_eq!(
            short_digest("sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"),
            "sha256:0123456789ab"
        );
        assert_eq!(short_digest("sha256:abc"), "sha256:abc");
        assert_eq!(short_digest("opaque"), "opaque");
        let binding = RoomAgentBinding {
            device_action_grants: vec![],
            agent_member_id: "agent-x".into(),
            agent_package_id: "scout".into(),
            agent_definition_digest: String::new(),
            display_name: "Scout".into(),
            owner_member_id: "human-a".into(),
            status: "active".into(),
            state: String::new(),
            generation: "1".into(),
            owner_eligible: true,
        };
        let bindings = vec![binding.clone()];
        assert_eq!(binding_for(&bindings, "agent-x"), Some(binding));
        assert_eq!(binding_for(&bindings, "scout"), None);
        assert_eq!(invocation_label(&InvocationState::Unknown), "unknown");
        assert_eq!(
            invoke_menu_title(&InvocationState::Refused("workspace_unavailable".into())).as_deref(),
            Some("This room has no workspace folder for the agent.")
        );
        assert_eq!(invoke_menu_title(&InvocationState::Unknown), None);
    }

    #[test]
    fn invoke_menu_shows_the_matched_run_state_or_the_acknowledged_label() {
        let acked = InvocationState::Acknowledged {
            request_id: "req-1".into(),
            session_id: "sess-1".into(),
            generation: "3".into(),
        };
        let run = |state: &str| -> RoomAgentRun {
            serde_json::from_value(serde_json::json!({
                "run_id": "r1", "room_id": "room-1", "agent_id": "scout",
                "session_id": "sess-1", "trigger_seq": 4, "thread_root_seq": 4,
                "state": state, "request_id": "req-1",
                "started_at": "2026-10-12T10:00:00Z", "updated_at": "2026-10-12T10:00:01Z"
            }))
            .unwrap()
        };
        assert_eq!(
            invoke_menu_label(&acked, Some(&run("thinking"))),
            "thinking"
        );
        assert_eq!(
            invoke_menu_label(&acked, Some(&run("cancelled"))),
            "cancelled"
        );
        // No (or no unambiguous) matched run keeps the acknowledged label.
        assert_eq!(invoke_menu_label(&acked, None), "queued");
        // Only acknowledged invocations ever show a run state.
        for state in [
            InvocationState::Pending,
            InvocationState::Unknown,
            InvocationState::Refused("invoke_refused".into()),
        ] {
            assert_eq!(
                invoke_menu_label(&state, Some(&run("thinking"))),
                invocation_label(&state)
            );
        }
    }

    #[test]
    fn picker_hides_present_agents_and_keeps_unresolved_ones() {
        let agent = |name: &str, error: Option<&str>| AgentSummary {
            name: name.into(),
            description: None,
            model: None,
            skills: 0,
            subagents: Vec::new(),
            error: error.map(Into::into),
        };
        let available = vec![
            agent("scout", None),
            agent("flux", None),
            agent("broken", Some("unresolved")),
        ];
        let names: Vec<String> = addable_agents(available.clone(), &["scout".into()], &[])
            .into_iter()
            .map(|a| a.name)
            .collect();
        assert_eq!(names, ["flux", "broken"]);

        // Federated rosters carry daemon member ids, not folder names: a
        // bound agent is hidden by its binding's package id; a revoked one
        // can be added again.
        let binding = |package: &str, status: &str| RoomAgentBinding {
            device_action_grants: vec![],
            agent_member_id: format!("agent-{package}-1"),
            agent_package_id: package.into(),
            agent_definition_digest: String::new(),
            display_name: package.into(),
            owner_member_id: "human-a".into(),
            status: status.into(),
            state: String::new(),
            generation: "1".into(),
            owner_eligible: true,
        };
        let present = vec!["agent-scout-1".to_string(), "agent-flux-1".to_string()];
        let names: Vec<String> = addable_agents(
            available,
            &present,
            &[binding("scout", "active"), binding("flux", "revoked")],
        )
        .into_iter()
        .map(|a| a.name)
        .collect();
        assert_eq!(names, ["flux", "broken"]);
    }

    #[test]
    fn unbound_local_agents_expose_fresh_review_target_without_binding() {
        let access = |s: &str| {
            serde_json::from_value(serde_json::json!({ "room_key": "r", "state": s })).unwrap()
        };
        let room: crate::rooms::Room = serde_json::from_value(serde_json::json!({
            "id": "r", "name": "R", "participants": [
                { "id": "alice", "display_name": "Alice", "kind": "human" },
                { "id": "builder", "display_name": "Builder", "kind": "agent" }
            ]
        }))
        .unwrap();
        let owner = [crate::rooms::RoomAgentOwner {
            agent_id: "builder".into(),
            owner_id: "alice".into(),
            owner_present: true,
        }];
        let (local, live) = (access("local"), access("live"));
        assert_eq!(
            unbound_local_agent_review(Some(&local), Some(&room), &[], "builder"),
            Some(("builder".into(), "Builder".into(), true))
        );
        assert_eq!(
            unbound_local_agent_review(Some(&local), Some(&room), &owner, "builder"),
            Some(("builder".into(), "Builder".into(), false))
        );
        for (a, id) in [(&local, "alice"), (&live, "builder"), (&local, "missing")] {
            assert_eq!(
                unbound_local_agent_review(Some(a), Some(&room), &[], id),
                None
            );
        }
    }
}
