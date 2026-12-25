//! The cards on which a person answers a call that waits, and the way an answer
//! takes to Ocean.

use gloo_net::http::Request;
use leptos::prelude::*;
use serde_json::{json, Value};
use wasm_bindgen::{closure::Closure, JsCast as _};

use crate::components::call_details;
use crate::daemon::{concise_error, waiting_permissions, Daemon, PendingPermission};
use crate::device::{in_time, Device};
use crate::permission::{permission_answer, ALWAYS_ALLOWED};
use crate::rooms::{author_display_name, Rooms};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Deny,
    Allow,
    /// Also for later calls of the tool, until the run ends.
    AlwaysAllow,
}

impl Answer {
    pub(crate) fn allows(self) -> bool {
        self != Self::Deny
    }

    fn wire(self) -> &'static str {
        match self {
            Self::Deny => "deny",
            Self::Allow => "allow",
            Self::AlwaysAllow => ALWAYS_ALLOWED,
        }
    }

    fn class(self) -> &'static str {
        match self {
            Self::Deny => "ocean-perm__deny",
            Self::Allow => "ocean-perm__approve",
            Self::AlwaysAllow => "ocean-perm__always",
        }
    }
}

/// What a person can answer to `card`, in the order of its buttons.
fn choices(card: &PendingPermission) -> Vec<(Answer, &'static str)> {
    if card.can_always_allow {
        vec![
            (Answer::Deny, "Deny"),
            (Answer::Allow, "Allow once"),
            (Answer::AlwaysAllow, "Always allow"),
        ]
    } else {
        vec![(Answer::Deny, "Deny"), (Answer::Allow, "Allow")]
    }
}

/// What became of an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    Recorded,
    /// The question is gone, so the card has to go as well.
    Settled(&'static str),
    /// The question still waits, or nobody knows.
    Failed(String),
}

impl Outcome {
    /// What the person reads about it.
    pub(crate) fn line(&self, answer: Answer, tool: &str) -> String {
        match self {
            Self::Recorded => {
                let answer = permission_answer(answer.allows(), Some(answer.wire()), None);
                format!("{tool}: {answer}")
            }
            Self::Settled(line) => format!("{tool}: {line}"),
            Self::Failed(line) => line.clone(),
        }
    }
}

/// `token` is the secret of the turn that asks, if this browser started it. A
/// connected device answers without one.
fn decision_body(
    permission_id: &str,
    answer: Answer,
    by_person: bool,
    token: Option<&str>,
) -> Value {
    let mut body = json!({
        "permission_id": permission_id,
        "decision": answer.wire(),
        "by_person": by_person,
    });
    if let Some(token) = token {
        body["decision_token"] = token.into();
    }
    body
}

fn outcome(status: u16, body: &str) -> Outcome {
    match status {
        200..300 => Outcome::Recorded,
        404 => Outcome::Settled("already answered"),
        _ => {
            let answer: Value = serde_json::from_str(body).unwrap_or_default();
            Outcome::Failed(match answer["message"].as_str() {
                Some(message) => message.into(),
                None => format!("permission decision failed: {}", concise_error(body)),
            })
        }
    }
}

/// An answer that got no reply may have arrived. The questions that still wait
/// tell.
fn outcome_without_reply(permission_id: &str, waiting: Result<Vec<String>, String>) -> Outcome {
    match waiting {
        Ok(ids) if ids.iter().any(|id| id == permission_id) => {
            Outcome::Failed("That answer did not reach Ocean. Answer again.".into())
        }
        Ok(_) => Outcome::Settled("answered"),
        Err(_) => Outcome::Failed(
            "Ocean did not reply, so nobody knows whether that answer arrived.".into(),
        ),
    }
}

/// Send one answer and find out what became of it.
pub(crate) async fn send_answer(
    base: &str,
    device: Device,
    permission_id: &str,
    answer: Answer,
    by_person: bool,
    token: Option<&str>,
) -> Outcome {
    let base = base.trim_end_matches('/');
    let request = Request::post(&format!("{base}/v1/permissions/{permission_id}/decision"))
        .json(&decision_body(permission_id, answer, by_person, token));
    let request = match request {
        Ok(request) => request,
        Err(error) => return Outcome::Failed(format!("permission encode error: {error}")),
    };
    let Some(reply) = in_time(request.send()).await else {
        device.find_computer().await;
        let waiting = waiting_permissions(base).await;
        let ids = waiting.map(|list| list.into_iter().map(|one| one.permission_id).collect());
        return outcome_without_reply(permission_id, ids);
    };
    let status = reply.status();
    if status == 401 {
        device.look_for_computer();
    }
    outcome(status, &reply.text().await.unwrap_or_default())
}

/// How the last question on a connected device ended, for a few seconds, and the
/// chat or room that it was asked in. The status line in the header has no room
/// for it there.
#[derive(Clone, Copy)]
pub struct LastAnswer(RwSignal<Option<(String, String)>>);

impl LastAnswer {
    pub(crate) fn new() -> Self {
        Self(RwSignal::new(None))
    }

    pub(crate) fn tell(self, place: &str, line: String) {
        let now = Some((place.to_string(), line));
        self.0.set(now.clone());
        #[cfg(target_arch = "wasm32")]
        leptos::task::spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(8_000).await;
            if self.0.try_get_untracked().flatten() == now {
                self.0.set(None);
            }
        });
    }

    #[cfg(test)]
    pub(crate) fn told(self) -> Option<(String, String)> {
        self.0.get_untracked()
    }
}

/// The questions of one chat or room, oldest first, and how the last one ended.
#[component]
pub fn Approvals(
    #[prop(into)] cards: Signal<Vec<PendingPermission>>,
    last: LastAnswer,
    /// The open chat or room.
    place: RwSignal<Option<String>>,
    /// Who asks. None where the page around the card says it.
    #[prop(into)]
    asks: Callback<String, Option<String>>,
    #[prop(into)] can_answer: Callback<PendingPermission, bool>,
    #[prop(into)] on_answer: Callback<(PendingPermission, Answer)>,
) -> impl IntoView {
    view! {
        {move || last.0.get().filter(|(at, _)| place.get().as_ref() == Some(at)).map(|(_, line)| view! {
            <p class="ocean-perms__last" role="status">{line}</p>
        })}
        <Show when=move || !cards.with(Vec::is_empty)>
            <ScrollBox class="ocean-perms" label="permission requests">
                <For
                    each=move || cards.get()
                    key=|card| card.permission_id.clone()
                    children=move |card| {
                        let id = card.permission_id.clone();
                        let deciding = Signal::derive(move || {
                            cards.with(|cards| cards.iter().any(|card| card.permission_id == id && card.deciding))
                        });
                        let id = card.permission_id.clone();
                        let asks = Signal::derive(move || asks.run(id.clone()));
                        let answer = can_answer.run(card.clone()).then_some(on_answer);
                        view! { <ApprovalCard card asks deciding on_answer=answer /> }
                    }
                />
            </ScrollBox>
        </Show>
    }
}

/// One question with everything the call would do, and the answers. Without
/// `on_answer` it can only be read here.
#[component]
fn ApprovalCard(
    card: PendingPermission,
    asks: Signal<Option<String>>,
    deciding: Signal<bool>,
    on_answer: Option<Callback<(PendingPermission, Answer)>>,
) -> impl IntoView {
    let tool = card.tool.clone();
    let details = card.details.clone();
    let needs_person = card.person_required;
    let read_only = on_answer.is_none();
    let buttons = on_answer.map(|on_answer| {
        let buttons: Vec<_> = choices(&card)
            .into_iter()
            .map(|(answer, label)| {
                let card = card.clone();
                view! {
                    <button
                        class=answer.class()
                        type="button"
                        disabled=move || deciding.get()
                        on:click=move |_| on_answer.run((card.clone(), answer))
                    >
                        {label}
                    </button>
                }
            })
            .collect();
        view! {
            <div class="ocean-perm__actions">{buttons}</div>
            {card.can_always_allow.then(|| view! {
                <p class="ocean-perm__note">
                    {format!("Always allow covers {} until this run ends.", card.tool)}
                </p>
            })}
        }
    });
    view! {
        <div
            class="ocean-perm"
            class:is-deciding=deciding
            class:is-readonly=read_only
            class:needs-person=needs_person
        >
            <div class="ocean-perm__head">
                <span class="ocean-perm__badge">"permission"</span>
                <span class="ocean-perm__tool">{tool}</span>
            </div>
            {move || asks.get().map(|asks| view! { <div class="ocean-perm__asks">{asks}</div> })}
            <div class="ocean-perm__reason">{card.reason}</div>
            {(!details.is_empty()).then(|| view! {
                <ScrollBox class="ocean-perm__args" label="what the call would do">
                    {call_details(details)}
                </ScrollBox>
            })}
            {read_only.then(|| view! {
                <p class="ocean-perm__note">
                    "Awaiting a decision from the surface that started this turn."
                </p>
            })}
            {buttons}
        </div>
    }
}

/// A box that scrolls, with a sign on it for as long as its end is out of sight.
#[component]
fn ScrollBox(class: &'static str, label: &'static str, children: Children) -> impl IntoView {
    let scroller = NodeRef::<leptos::html::Div>::new();
    let end = NodeRef::<leptos::html::Div>::new();
    let more = RwSignal::new(false);
    let watching = StoredValue::new_local(None);
    Effect::new(move |_| {
        let (Some(scroller), Some(end)) = (scroller.get(), end.get()) else {
            return;
        };
        let seen = Closure::<dyn FnMut(js_sys::Array)>::new(move |entries: js_sys::Array| {
            let last: web_sys::IntersectionObserverEntry = entries.pop().unchecked_into();
            more.try_set(!last.is_intersecting());
        });
        let options = web_sys::IntersectionObserverInit::new();
        options.set_root(Some(scroller.as_ref()));
        let observer = web_sys::IntersectionObserver::new_with_options(
            seen.as_ref().unchecked_ref(),
            &options,
        );
        if let Ok(observer) = observer {
            observer.observe(&end);
            watching.set_value(Some((observer, seen)));
        }
    });
    on_cleanup(move || {
        watching.update_value(|watching| {
            if let Some((observer, _)) = watching.take() {
                observer.disconnect();
            }
        });
    });
    view! {
        <div class="scroll-box">
            <div class=class node_ref=scroller role="region" aria-label=label tabindex="0">
                {children()}
                <div class="scroll-box__end" node_ref=end></div>
            </div>
            <Show when=move || more.get()>
                <span class="scroll-box__more" aria-hidden="true">"More below"</span>
            </Show>
        </div>
    }
}

/// What the agents of the open room wait for, on a connected device. A room's
/// work card has only a short name for most calls, and its route is the owner's,
/// so the questions stand above the message box as they do in a chat.
#[component]
pub fn RoomApprovals(daemon: Daemon, rooms: Rooms) -> impl IntoView {
    let deciding = RwSignal::new(None::<String>);
    let waiting = daemon.permission_list;
    let cards = Signal::derive(move || {
        let Some(key) = rooms.open_key.get() else {
            return Vec::new();
        };
        let cards = waiting.with(|waiting| room_cards(waiting, &key));
        cards
            .into_iter()
            .map(|card| PendingPermission {
                deciding: deciding.with(|id| id.as_ref() == Some(&card.permission_id)),
                ..card
            })
            .collect::<Vec<_>>()
    });
    let asks = move |id: String| {
        let agent = rooms.runs.with(|runs| {
            let asks = runs.iter().find(|run| {
                let pending = run.pending_permission.as_ref();
                pending.is_some_and(|pending| pending.permission_id == id)
            });
            asks.map(|run| run.agent_id.clone())
        })?;
        Some(author_display_name(
            rooms.open_room.get().as_ref(),
            rooms.access.get().as_ref(),
            &agent,
        ))
    };
    let last = daemon.last_answer;
    let on_answer = move |(card, answer): (PendingPermission, Answer)| {
        let Some(room) = rooms.open_key.get_untracked() else {
            return;
        };
        let daemon = daemon.clone();
        deciding.set(Some(card.permission_id.clone()));
        leptos::task::spawn_local(async move {
            let base = daemon.url.get_untracked();
            let id = &card.permission_id;
            let outcome = send_answer(&base, daemon.device, id, answer, true, None).await;
            if !matches!(outcome, Outcome::Failed(_)) {
                daemon.forget_waiting(id);
            }
            last.tell(&room, outcome.line(answer, &card.tool));
            deciding.try_set(None);
        });
    };
    view! { <Approvals cards last place=rooms.open_key asks can_answer=|_| true on_answer /> }
}

fn room_cards(waiting: &[crate::daemon::PermissionSnapshot], room: &str) -> Vec<PendingPermission> {
    let mut cards: Vec<_> = waiting
        .iter()
        .filter(|one| one.room.as_deref() == Some(room))
        .cloned()
        .map(|one| {
            let session = one.session_id.clone().unwrap_or_default();
            one.into_card(&session)
        })
        .collect();
    // The daemon lists the newest first.
    cards.reverse();
    cards
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::PermissionSnapshot;

    fn waiting(id: &str, room: Option<&str>, always: bool) -> PermissionSnapshot {
        serde_json::from_value(json!({
            "permission_id": id,
            "session_id": "s1",
            "tool": "bash",
            "args": { "command": "cargo test\nrm -rf target" },
            "person_required": !always,
            "can_always_allow": always,
            "room": room,
        }))
        .unwrap()
    }

    #[test]
    fn a_question_that_needs_a_person_has_no_answer_for_later_calls() {
        let labels = |always| -> Vec<_> {
            let card = waiting("p1", None, always).into_card("s1");
            choices(&card).into_iter().map(|(_, label)| label).collect()
        };
        assert_eq!(labels(true), ["Deny", "Allow once", "Always allow"]);
        assert_eq!(labels(false), ["Deny", "Allow"]);
    }

    #[test]
    fn a_device_sends_no_secret_and_the_third_answer_covers_the_run() {
        let always = decision_body("p1", Answer::AlwaysAllow, true, None);
        assert_eq!(
            always,
            json!({ "permission_id": "p1", "decision": "allow_session", "by_person": true })
        );
        let own = decision_body("p1", Answer::Deny, false, Some("secret"));
        assert_eq!(own["decision"], "deny");
        assert_eq!(own["decision_token"], "secret");
    }

    #[test]
    fn a_card_says_allowed_only_when_ocean_said_so() {
        let told = |outcome: Outcome| outcome.line(Answer::Allow, "bash");
        assert_eq!(told(outcome(200, "")), "bash: allowed");
        assert_eq!(told(outcome(404, "")), "bash: already answered");
        let refusal = r#"{"error":"needs_person","message":"A person has to answer this."}"#;
        assert_eq!(told(outcome(409, refusal)), "A person has to answer this.");
        assert_eq!(
            told(outcome(502, "Bad gateway")),
            "permission decision failed: Bad gateway"
        );
        // The tap got no reply.
        let after = |waiting| outcome_without_reply("p1", waiting);
        assert!(matches!(after(Ok(vec!["p1".into()])), Outcome::Failed(_)));
        assert!(matches!(after(Err("offline".into())), Outcome::Failed(_)));
        assert_eq!(told(after(Ok(vec!["p2".into()]))), "bash: answered");
        let always = Outcome::Recorded.line(Answer::AlwaysAllow, "bash");
        assert_eq!(always, "bash: always allowed");
    }

    #[test]
    fn a_room_shows_its_own_questions_whole_and_oldest_first() {
        let list = [
            waiting("new", Some("studio"), true),
            waiting("other", Some("garden"), true),
            waiting("chat", None, true),
            waiting("old", Some("studio"), true),
        ];
        let cards = room_cards(&list, "studio");
        let ids: Vec<_> = cards
            .iter()
            .map(|card| card.permission_id.as_str())
            .collect();
        assert_eq!(ids, ["old", "new"]);
        assert_eq!(cards[0].details, ["command: cargo test", "  rm -rf target"]);

        // The work card asks only where its own route is open.
        let card = include_str!("room_work_card.rs");
        assert!(card.contains("awaiting_permission && !device.is_on()"));
    }
    /// The buttons follow the last line, so no part of a call that needs a person
    /// is out of sight without a sign, and they come after its text.
    #[test]
    fn a_call_that_needs_a_person_is_shown_whole_above_its_buttons() {
        let source = include_str!("approvals.rs");
        let (_, card) = source
            .split_once("class:needs-person=needs_person")
            .unwrap();
        let (card, _) = card.split_once("#[cfg(test)]").unwrap();
        let (_, below) = card.split_once("{call_details(details)}").unwrap();
        assert!(below.contains("{buttons}"));

        let css = include_str!("../../../styles/transcript.css");
        for (selector, style) in [
            (".needs-person .ocean-perm__args {", "max-height: none;"),
            (".needs-person button {", "needs-person-buttons 1s step-end"),
        ] {
            let (_, rule) = css.split_once(selector).unwrap();
            assert!(rule.split_once('}').unwrap().0.contains(style));
        }
        // The narrow layout cuts only the details of other calls.
        let compact = include_str!("../../../styles/compact.css");
        assert_eq!(compact.matches(".ocean-perm__args {").count(), 1);
        assert!(compact.contains(".ocean-perm:not(.needs-person) .ocean-perm__args {"));
    }
}
