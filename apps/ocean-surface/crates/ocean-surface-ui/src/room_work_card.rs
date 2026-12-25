//! Room agent work cards (team-platform P3).
//!
//! One card per room-convened agent turn, driven by the daemon's
//! `room_agent_run` projection. The header is always live (state, elapsed,
//! tool count, changed files); opening the card loads that turn's real steps
//! from the owner's agent session and renders them with the session
//! transcript's own `AssistantTurn` — the same tool groups, thinking, and
//! component blocks as direct chat. Steps are collapsed by default.

use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::daemon::Daemon;
use crate::model::{Block, Role, Turn};
use crate::permission::PermissionDetail;
use crate::rooms::{name_initials, RoomAgentRun, RoomAgentRunState, RoomMailDraftCard, Rooms};

/// Short status label for a run state (no instructional copy).
pub(crate) fn state_label(state: &RoomAgentRunState) -> String {
    match state {
        RoomAgentRunState::Queued => "queued".into(),
        RoomAgentRunState::Thinking => "thinking".into(),
        RoomAgentRunState::RunningTool { label } => label.clone(),
        RoomAgentRunState::AwaitingPermission => "needs approval".into(),
        RoomAgentRunState::AwaitingReply => "waiting on reply".into(),
        RoomAgentRunState::Done => "done".into(),
        RoomAgentRunState::Failed { reason } if reason == "turn_failed" => "failed".into(),
        RoomAgentRunState::Failed { reason } => format!("failed · {reason}"),
        RoomAgentRunState::Cancelled => "cancelled".into(),
        RoomAgentRunState::Unknown => "working".into(),
    }
}

/// Stable CSS state token for styling (`data-state`).
pub(crate) fn state_token(state: &RoomAgentRunState) -> &'static str {
    match state {
        RoomAgentRunState::Queued => "queued",
        RoomAgentRunState::Thinking | RoomAgentRunState::Unknown => "thinking",
        RoomAgentRunState::RunningTool { .. } => "tool",
        RoomAgentRunState::AwaitingPermission => "approval",
        RoomAgentRunState::AwaitingReply => "reply",
        RoomAgentRunState::Done => "done",
        RoomAgentRunState::Failed { .. } => "failed",
        RoomAgentRunState::Cancelled => "cancelled",
    }
}

/// Compact elapsed time: `4s`, `1m 07s`, `1h 02m`.
pub(crate) fn elapsed_label(ms: f64) -> String {
    let secs = (ms.max(0.0) / 1000.0).floor() as u64;
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m {:02}s", secs / 60, secs % 60),
        _ => format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60),
    }
}

/// Assistant turns for this run, bounded by the next user turn. `None` when its
/// prompt is not among `turns`.
///
/// New prompts carry the work card's unique run ID, including scheduled wakes
/// that may share a transcript anchor. Older mention prompts retain the legacy
/// `[#<seq>] … «— mention` lookup. An explicit different run ID never falls
/// back to the transcript anchor.
pub(crate) fn run_turns(turns: &[Turn], trigger_seq: u64, run_id: &str) -> Option<Vec<Turn>> {
    let needle = format!("[#{trigger_seq}] ");
    let marker = format!("Room agent run: {run_id}");
    let marks = |turn: &Turn, legacy: bool| {
        if turn.role != Role::User {
            return false;
        }
        let lines: Vec<_> = turn
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Text(text) => Some(text.lines()),
                _ => None,
            })
            .flatten()
            .collect();
        if lines
            .iter()
            .any(|line| line.starts_with("Room agent run: "))
        {
            return !legacy && lines.contains(&marker.as_str());
        }
        legacy
            && lines
                .iter()
                .any(|line| line.starts_with(&needle) && line.ends_with("«— mention"))
    };
    let start = turns
        .iter()
        .rposition(|turn| marks(turn, false))
        .or_else(|| turns.iter().rposition(|turn| marks(turn, true)))?;
    let steps = turns[start + 1..].iter();
    Some(
        steps
            .take_while(|turn| turn.role == Role::Assistant)
            .cloned()
            .collect(),
    )
}

/// Both successful and failed fetches belong only to the latest open card request.
fn steps_request_is_current(
    ticket: u64,
    latest: u64,
    open: bool,
    expected: &RoomAgentRun,
    current: Option<&RoomAgentRun>,
) -> bool {
    ticket == latest && open && current == Some(expected)
}

fn parse_ms(rfc3339: &str) -> f64 {
    js_sys::Date::parse(rfc3339)
}

fn mail_draft_preview(draft: RoomMailDraftCard) -> impl IntoView {
    view! {
        <div class="room-card__mail" role="group" aria-label="Mail draft">
            <div>"To " {draft.recipient}</div>
            <div>"Subject " {draft.subject}</div>
            <div class="room-card__mail-body">{draft.body}</div>
        </div>
    }
}

/// One live work card for `run_id` in the open room.
#[component]
pub fn RoomWorkCard(run_id: String, rooms: Rooms, daemon: StoredValue<Daemon>) -> impl IntoView {
    let run_id = StoredValue::new(run_id);
    let run = Memo::new(move |_| {
        let id = run_id.get_value();
        rooms
            .runs
            .with(|runs| runs.iter().find(|r| r.run_id == id).cloned())
    });

    // Live elapsed clock while the run is active.
    let now = RwSignal::new(js_sys::Date::now());
    let ticker = set_interval_with_handle(
        move || now.set(js_sys::Date::now()),
        std::time::Duration::from_secs(1),
    )
    .ok();
    on_cleanup(move || {
        if let Some(handle) = ticker {
            handle.clear();
        }
    });
    let elapsed = move || {
        run.get().map(|r| {
            let start = parse_ms(&r.started_at);
            let end = if r.state.is_terminal() {
                parse_ms(&r.updated_at)
            } else {
                now.get()
            };
            elapsed_label(end - start)
        })
    };

    // Steps load on open and refresh as the run advances while open.
    let open = RwSignal::new(false);
    let steps: RwSignal<Vec<Turn>> = RwSignal::new(Vec::new());
    // Hoisted: a turbofish inside a `view!` attribute parses as a tag opener.
    let step_indices = move || -> Vec<usize> { (0..steps.with(Vec::len)).collect() };
    let steps_error = RwSignal::new(None::<String>);
    // Atomic ownership outlives disposed signals, so cleanup rejects a late
    // completion before it can read or write a destroyed card.
    let request_ticket = Arc::new(AtomicU64::new(0));
    on_cleanup({
        let request_ticket = request_ticket.clone();
        move || {
            request_ticket.fetch_add(1, Ordering::SeqCst);
        }
    });
    Effect::new(move |_| {
        let ticket = request_ticket
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1);
        if !open.get() {
            return;
        }
        let Some(r) = run.get() else { return };
        let base = rooms.url.get();
        let request_ticket = request_ticket.clone();
        spawn_local(async move {
            let result = crate::daemon::fetch_run_turns(&base, &r.session_id, |turns| {
                run_turns(turns, r.trigger_seq, &r.run_id)
            })
            .await;
            let latest = request_ticket.load(Ordering::SeqCst);
            if ticket != latest {
                return;
            }
            let current = run.get_untracked();
            if rooms.url.get_untracked() != base
                || !steps_request_is_current(
                    ticket,
                    latest,
                    open.get_untracked(),
                    &r,
                    current.as_ref(),
                )
            {
                return;
            }
            match result {
                Ok(turns) => {
                    steps.set(turns);
                    steps_error.set(None);
                }
                Err(e) => steps_error.set(Some(e)),
            }
        });
    });

    // Display-only: this page's acknowledged invocation started the run. It
    // never changes who may decide below — every card's approval goes through
    // the operator-gated run permission route.
    let own = Memo::new(move |_| rooms.run_is_own(&run_id.get_value()));
    // Exact cancel of this page's own unfinished run by its daemon request
    // id. Nothing is applied optimistically: the card reads Cancelled only
    // when the daemon's run frame says so.
    let own_cancel = Memo::new(move |_| rooms.own_run_cancel(&run_id.get_value()));

    // Team-platform P4: the owner decides a pending tool permission here.
    // Nothing is applied optimistically; the next run frame clears the row.
    let deciding = RwSignal::new(false);
    let decide_error = RwSignal::new(None::<String>);
    let decide = move |permission: crate::rooms::RoomRunPermission, allow: bool| {
        if deciding.get_untracked() {
            return;
        }
        let Some(key) = rooms.open_key.get_untracked() else {
            return;
        };
        let base = rooms.url.get_untracked();
        let id = run_id.get_value();
        deciding.set(true);
        decide_error.set(None);
        spawn_local(async move {
            let result =
                crate::rooms::decide_run_permission(&base, &key, &id, &permission, allow).await;
            deciding.set(false);
            if let Err(e) = result {
                decide_error.set(Some(e));
            }
        });
    };

    // `RoomApprovals` asks on a connected device: this route is the owner's.
    let device = daemon.with_value(|daemon| daemon.device);

    view! {
        {move || run.get().map(|r| {
            let agent = crate::rooms::author_display_name(
                rooms.open_room.get().as_ref(),
                rooms.access.get().as_ref(),
                &r.agent_id,
            );
            let initials = name_initials(&agent);
            let token = state_token(&r.state);
            let label = state_label(&r.state);
            let active = !r.state.is_terminal();
            let files = r.files_changed.clone();
            let file_count = files.len();
            let tool_count = r.tool_count;
            let summary = r.summary.clone();
            let awaiting_permission = matches!(r.state, RoomAgentRunState::AwaitingPermission);
            let draft = awaiting_permission.then_some(r.pending_mail_draft).flatten();
            let decides_here = awaiting_permission && !device.is_on();
            let pending = decides_here.then_some(r.pending_permission).flatten();
            view! {
                <section
                    class="room-card"
                    data-state=token
                    aria-label=format!("{agent} work")
                >
                    <div class="room-card__bar">
                    <button
                        class="room-card__head"
                        type="button"
                        aria-expanded=move || open.get().to_string()
                        on:click=move |_| open.update(|o| *o = !*o)
                    >
                        <span class="room-card__avatar" aria-hidden="true">{initials}</span>
                        <span class="room-card__agent">{agent.clone()}</span>
                        {move || own.get().then(|| view! {
                            <span class="room-card__own" title="Invoked by you">"yours"</span>
                        })}
                        <span class="room-card__state">
                            <span class="room-card__dot" class:is-live=active aria-hidden="true"></span>
                            <span class="room-card__label">{label}</span>
                        </span>
                        <span class="room-card__meta">
                            {(tool_count > 0).then(|| view! {
                                <span class="room-card__stat" title="tool calls">{tool_count}</span>
                            })}
                            {(file_count > 0).then(|| view! {
                                <span class="room-card__stat room-card__stat--files" title="files changed">
                                    {format!("{file_count} file{}", if file_count == 1 { "" } else { "s" })}
                                </span>
                            })}
                            <span class="room-card__elapsed">{elapsed}</span>
                        </span>
                        <span class="room-card__chevron" class:is-open=move || open.get() aria-hidden="true">
                            <crate::icons::ChevronDown />
                        </span>
                    </button>
                    {move || own_cancel.get().map(|cancel| view! {
                        <button
                            class="room-card__cancel"
                            type="button"
                            aria-label="Cancel this run"
                            title="Cancel this run"
                            disabled=cancel.in_flight
                            on:click=move |_| rooms.cancel_own_run(&run_id.get_value())
                        >
                            <crate::icons::Stop />
                        </button>
                    })}
                    </div>
                    {draft.map(|draft| mail_draft_preview(*draft))}
                    // Keyed: the next question gets new buttons, so a second click
                    // on these cannot answer it.
                    <For
                        each=move || pending.clone()
                        key=|p| p.permission_id.clone()
                        children=move |p| {
                            let allow_p = p.clone();
                            let deny_p = p.clone();
                            let details: Vec<String> =
                                p.details.iter().flat_map(PermissionDetail::lines).collect();
                            view! {
                                {(!details.is_empty()).then(|| view! {
                                    <div class="room-card__call">
                                        {crate::components::call_details(details)}
                                    </div>
                                })}
                                <div
                                    class="room-card__approval"
                                    class:needs-person=p.person_required
                                    role="group"
                                    aria-label="Permission request"
                                >
                                    <span class="room-card__approval-tool">{p.tool_label}</span>
                                    <button
                                        class="room-card__decide room-card__decide--allow"
                                        type="button"
                                        aria-label="Approve"
                                        title="Approve"
                                        disabled=move || deciding.get()
                                        on:click=move |_| decide(allow_p.clone(), true)
                                    >
                                        <crate::icons::Check />
                                    </button>
                                    <button
                                        class="room-card__decide room-card__decide--deny"
                                        type="button"
                                        aria-label="Deny"
                                        title="Deny"
                                        disabled=move || deciding.get()
                                        on:click=move |_| decide(deny_p.clone(), false)
                                    >
                                        <crate::icons::Close />
                                    </button>
                                </div>
                            }
                        }
                    />
                    {move || decide_error.get().map(|e| view! {
                        <div class="room-card__error room-card__error--decide" role="alert">{e}</div>
                    })}
                    {move || own_cancel.get().and_then(|cancel| cancel.error).map(|e| view! {
                        <div class="room-card__error room-card__error--cancel" role="alert">{e}</div>
                    })}
                    // Chat-grade markdown; `markdown::render` textifies raw HTML.
                    {summary.map(|s| view! {
                        <div class="room-card__summary md" inner_html=crate::markdown::render(&s)></div>
                    })}
                    <Show when=move || open.get()>
                        {
                            let files = files.clone();
                            view! {
                                <div class="room-card__body">
                                    {(!files.is_empty()).then(|| view! {
                                        <ul class="room-card__files" aria-label="files changed">
                                            {files.iter().map(|f| view! {
                                                <li class="room-card__file">{f.clone()}</li>
                                            }).collect_view()}
                                        </ul>
                                    })}
                                    {move || steps_error.get().map(|e| view! {
                                        <div class="room-card__error">{e}</div>
                                    })}
                                    <div class="room-card__steps">
                                        <For
                                            each=step_indices
                                            key=|i| *i
                                            children=move |i| view! {
                                                <crate::transcript::AssistantTurn
                                                    idx=i
                                                    turns=steps
                                                    daemon=daemon.get_value()
                                                    detached=true
                                                />
                                            }
                                        />
                                    </div>
                                </div>
                            }
                        }
                    </Show>
                </section>
            }
        })}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(text: &str) -> Turn {
        Turn::user(text)
    }

    fn assistant(text: &str) -> Turn {
        Turn {
            turn_id: None,
            role: Role::Assistant,
            blocks: vec![Block::Text(text.into())],
        }
    }

    fn prompt(seq: u64) -> String {
        format!("header\n--- recent room transcript ---\n[#{}] ada: earlier\n[#{seq}] ada: @helper fix it  «— mention\n--- end transcript ---", seq - 1)
    }

    #[test]
    fn mail_draft_preview_renders_the_full_body_as_text() {
        // This CSR crate cannot serialize a complete view to HTML. Check the
        // card uses text children, then exercise Leptos's text renderer.
        let source = include_str!("room_work_card.rs");
        let (_, preview) = source.split_once("fn mail_draft_preview(").unwrap();
        let (preview, _) = preview.split_once("/// One live work card").unwrap();
        assert!(preview.contains(r#"<div class="room-card__mail-body">{draft.body}</div>"#));
        assert!(preview.contains("{draft.recipient}") && preview.contains("{draft.subject}"));
        assert!(!preview.contains("inner_html"));

        let body = format!(
            "First line\n\n{}  Last line with <script>alert(1)</script> & a [link](https://example.test)",
            "Long line\n".repeat(500)
        );
        let draft: RoomMailDraftCard = serde_json::from_value(serde_json::json!({
            "draft_id": "draft-1",
            "version_id": "v1",
            "version": 1,
            "kind": {"kind": "compose"},
            "recipient": "recipient@example.test",
            "subject": "<b>Draft</b>",
            "body": body
        }))
        .unwrap();
        assert_eq!(draft.recipient.to_html(), "recipient@example.test");
        assert_eq!(draft.subject.to_html(), "&lt;b&gt;Draft&lt;/b&gt;");
        let rendered = draft.body.to_html();
        assert_eq!(
            rendered,
            body.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        );
    }

    #[test]
    fn the_call_a_person_allows_is_shown_above_the_buttons() {
        let source = include_str!("room_work_card.rs");
        let (_, card) = source.split_once("key=|p| p.permission_id").unwrap();
        let (call, buttons) = card.split_once(r#"class="room-card__approval""#).unwrap();
        assert!(call.contains("crate::components::call_details(details)"));
        assert!(buttons.contains("class:needs-person=p.person_required"));
        assert!(buttons.contains("decide(allow_p.clone(), true)"));
    }

    #[test]
    fn run_turns_selects_the_convene_marked_by_trigger_seq() {
        let turns = vec![
            user(&prompt(3)),
            assistant("first answer"),
            user(&prompt(9)),
            assistant("second step"),
            assistant("second answer"),
            user(&prompt(12)),
            assistant("third"),
        ];
        let got: Vec<_> = run_turns(&turns, 9, "legacy")
            .unwrap()
            .into_iter()
            .map(|t| match &t.blocks[0] {
                Block::Text(s) => s.clone(),
                _ => String::new(),
            })
            .collect();
        assert_eq!(got, vec!["second step", "second answer"]);
        assert_eq!(run_turns(&turns, 3, "legacy").unwrap().len(), 1);
        assert!(run_turns(&turns, 99, "legacy").is_none());
        // `[#8] … ` context lines that are not the mention never match.
        assert!(run_turns(&turns, 8, "legacy").is_none());
    }

    #[test]
    fn run_turns_distinguishes_scheduled_runs_with_the_same_anchor() {
        let scheduled = |id: &str| {
            format!(
            "scheduled wake\nRoom agent run: {id}\n--- recent room transcript ---\n[#9] ada: context\n--- end transcript ---"
        )
        };
        let turns = vec![
            user(&prompt(9)),
            assistant("mention"),
            user(&scheduled("first")),
            assistant("thinking"),
            assistant("tool activity"),
            user(&scheduled("second")),
            assistant("second update"),
            user(&format!("Room agent run: later-mention\n{}", prompt(9))),
            assistant("later mention"),
        ];
        assert_eq!(run_turns(&turns, 9, "first").unwrap().len(), 2);
        assert!(matches!(
            &run_turns(&turns, 9, "second").unwrap()[0].blocks[0],
            Block::Text(text) if text == "second update"
        ));
        assert!(matches!(
            &run_turns(&turns, 9, "later-mention").unwrap()[0].blocks[0],
            Block::Text(text) if text == "later mention"
        ));
        assert!(matches!(
            &run_turns(&turns, 9, "legacy").unwrap()[0].blocks[0],
            Block::Text(text) if text == "mention"
        ));
        assert!(run_turns(&turns[2..], 9, "missing").is_none());
        let empty = vec![
            user("scheduled wake\nRoom agent run: empty"),
            assistant("empty room update"),
        ];
        assert_eq!(run_turns(&empty, 0, "empty").unwrap().len(), 1);
    }

    #[test]
    fn stale_steps_success_and_error_cannot_replace_terminal_result() {
        let terminal: RoomAgentRun = serde_json::from_value(serde_json::json!({
            "run_id": "run", "room_id": "room", "agent_id": "agent",
            "session_id": "session", "trigger_seq": 9, "thread_root_seq": 9,
            "state": "done", "started_at": "2026-10-09T10:00:00Z",
            "updated_at": "2026-10-09T10:01:00Z"
        }))
        .unwrap();
        let mut shown = Ok("initial");
        // The terminal request completes first; earlier success and error
        // completions must both leave its full transcript intact.
        for (ticket, result) in [
            (2, Ok("terminal")),
            (1, Ok("thinking")),
            (1, Err("old error")),
        ] {
            if steps_request_is_current(ticket, 2, true, &terminal, Some(&terminal)) {
                shown = result;
            }
        }
        assert_eq!(shown, Ok("terminal"));
        assert!(!steps_request_is_current(
            2,
            2,
            false,
            &terminal,
            Some(&terminal)
        ));
        let mut changed = terminal.clone();
        changed.session_id = "other-session".into();
        assert!(!steps_request_is_current(
            2,
            2,
            true,
            &terminal,
            Some(&changed)
        ));
        changed = terminal.clone();
        changed.trigger_seq = 10;
        assert!(!steps_request_is_current(
            2,
            2,
            true,
            &terminal,
            Some(&changed)
        ));
        assert!(!steps_request_is_current(2, 2, true, &terminal, None));
        // A run frame can update the memo before its Effect advances the
        // request ticket. Reject the older snapshot in that gap as well.
        let mut thinking = terminal.clone();
        thinking.state = RoomAgentRunState::Thinking;
        assert!(!steps_request_is_current(
            2,
            2,
            true,
            &thinking,
            Some(&terminal)
        ));
        // Closing/reopening or disposing advances custody even for the same run.
        assert!(!steps_request_is_current(
            2,
            3,
            true,
            &terminal,
            Some(&terminal)
        ));
    }

    #[test]
    fn labels_and_tokens_cover_every_state() {
        assert_eq!(
            state_label(&RoomAgentRunState::Failed {
                reason: "turn_failed".into()
            }),
            "failed"
        );
        assert_eq!(state_label(&RoomAgentRunState::Queued), "queued");
        assert_eq!(
            state_label(&RoomAgentRunState::RunningTool {
                label: "bash cargo test".into()
            }),
            "bash cargo test"
        );
        assert_eq!(
            state_label(&RoomAgentRunState::Failed {
                reason: "boom".into()
            }),
            "failed · boom"
        );
        assert_eq!(
            state_token(&RoomAgentRunState::AwaitingPermission),
            "approval"
        );
        assert_eq!(state_token(&RoomAgentRunState::Unknown), "thinking");
    }

    #[test]
    fn elapsed_label_is_compact() {
        assert_eq!(elapsed_label(4_200.0), "4s");
        assert_eq!(elapsed_label(67_000.0), "1m 07s");
        assert_eq!(elapsed_label(3_720_000.0), "1h 02m");
        assert_eq!(elapsed_label(-5.0), "0s");
    }
}
