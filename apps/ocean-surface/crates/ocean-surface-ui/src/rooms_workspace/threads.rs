//! One-level thread helpers and the right-rail thread panel.

use std::collections::{HashMap, HashSet};

use leptos::prelude::*;

use super::access::access_allows_thread_writes;
use super::author_name;
use super::format::{author_kind_badge, avatar_identity_class, canonical_wire_clock_time};
use super::mentions::MentionState;
use crate::device::Feature;
use crate::older::OlderRows;
use crate::room_messages;
use crate::rooms::{RoomAccessState, RoomMessage, RoomMessageKind, Rooms};

/// Whether to show the "No messages yet" empty state in the transcript.
pub(super) fn show_transcript_empty(
    tail_is_live: bool,
    roots_empty: bool,
    older: OlderRows,
) -> bool {
    roots_empty && tail_is_live && older == OlderRows::None
}

/// The rows of the timeline: top-level messages, without routine audits.
pub(super) fn timeline_roots(transcript: &[RoomMessage]) -> Vec<RoomMessage> {
    transcript
        .iter()
        .filter(|message| {
            message.thread_parent_seq.is_none() && !room_messages::is_convene_audit(message)
        })
        .cloned()
        .collect()
}

/// Direct replies per root, counted in one pass for every timeline row.
pub(super) fn reply_counts(transcript: &[RoomMessage]) -> HashMap<u64, usize> {
    let mut counts = HashMap::new();
    for root in transcript.iter().filter_map(|row| row.thread_parent_seq) {
        *counts.entry(root).or_default() += 1;
    }
    counts
}

pub(super) fn should_show_thread_button(message: &RoomMessage) -> bool {
    message.thread_parent_seq.is_none() && matches!(message.kind, RoomMessageKind::Message)
}

pub(super) fn is_thread_open(selected_thread_root_seq: Option<u64>, root_seq: u64) -> bool {
    selected_thread_root_seq == Some(root_seq)
}

/// Right-rail thread view: the root message, its direct replies, and the
/// thread reply composer. `thread` holds the root and then the replies. Draft,
/// in-flight latch, and mention state are owned by `RoomsWorkspace`.
#[component]
pub(super) fn ThreadPanel(
    rooms: Rooms,
    root: RoomMessage,
    thread: Memo<Vec<RoomMessage>>,
    member_ids: Memo<HashSet<String>>,
    thread_composer: RwSignal<String>,
    thread_send_in_flight: RwSignal<bool>,
    mention: MentionState,
    on_send: Callback<()>,
) -> impl IntoView {
    let full_ts = root.created_at.clone();
    let root_is_system = matches!(
        root.kind,
        RoomMessageKind::System
            | RoomMessageKind::ParticipantJoined
            | RoomMessageKind::ParticipantLeft
    );
    view! {
        <div class="rooms-workspace__right-thread">
            <div
                class="rooms-workspace__right-thread-transcript"
                role="log"
                aria-label="Thread replies"
            >
                <div
                    class="rooms-workspace__msg rooms-workspace__msg--thread-root"
                    class:rooms-workspace__msg--system=root_is_system
                >
                    <div class=if root_is_system {
                        "rooms-workspace__msg-avatar".to_string()
                    } else {
                        format!(
                            "rooms-workspace__msg-avatar {}",
                            avatar_identity_class(&root.author_id)
                        )
                    }>
                        {if root_is_system {
                            view! { <crate::icons::Waves /> }.into_any()
                        } else {
                            { let id = root.author_id.clone(); move || crate::rooms::name_initials(&author_name(rooms, &id)) }.into_any()
                        }}
                    </div>
                    <div class="rooms-workspace__msg-body">
                        <div class="rooms-workspace__msg-author">
                            <span class="rooms-workspace__msg-name">{ let id = root.author_id.clone(); move || author_name(rooms, &id) }</span>
                            {author_kind_badge(root.author_kind, root_is_system).map(|label| view! {
                                <span class="rooms-workspace__msg-kind">{label}</span>
                            })}
                            <time
                                class="rooms-workspace__msg-time"
                                datetime=full_ts.clone()
                                aria-label=full_ts.clone()
                                title=full_ts.clone()
                            >
                                {canonical_wire_clock_time(&full_ts)}
                            </time>
                        </div>
                        <div class="rooms-workspace__msg-text">
                            {crate::room_markdown::body_view(root.body.clone(), member_ids)}
                        </div>
                    </div>
                </div>
                <For
                    each=move || thread.with(|rows| rows.iter().skip(1).cloned().collect::<Vec<_>>())
                    key=|m: &RoomMessage| m.seq
                    children=move |reply: RoomMessage| {
                        let full_ts = reply.created_at.clone();
                        let is_system = room_messages::is_compact_system_row(&reply);
                        view! {
                            <div
                                class="rooms-workspace__msg rooms-workspace__msg--thread-reply"
                                class:rooms-workspace__msg--system=is_system
                            >
                                <div class=if is_system {
                                    "rooms-workspace__msg-avatar".to_string()
                                } else {
                                    format!(
                                        "rooms-workspace__msg-avatar {}",
                                        avatar_identity_class(&reply.author_id)
                                    )
                                }>
                                    {if is_system {
                                        view! { <crate::icons::Waves /> }.into_any()
                                    } else {
                                        { let id = reply.author_id.clone(); move || crate::rooms::name_initials(&author_name(rooms, &id)) }.into_any()
                                    }}
                                </div>
                                <div class="rooms-workspace__msg-body">
                                    <div class="rooms-workspace__msg-author">
                                        <span class="rooms-workspace__msg-name">{ let id = reply.author_id.clone(); move || author_name(rooms, &id) }</span>
                                        {author_kind_badge(reply.author_kind, is_system).map(|label| view! {
                                            <span class="rooms-workspace__msg-kind">{label}</span>
                                        })}
                                        <time
                                            class="rooms-workspace__msg-time"
                                            datetime=full_ts.clone()
                                            aria-label=full_ts.clone()
                                            title=full_ts.clone()
                                        >
                                            {canonical_wire_clock_time(&full_ts)}
                                        </time>
                                    </div>
                                    <div class="rooms-workspace__msg-text">
                                        {crate::room_markdown::body_view(reply.body.clone(), member_ids)}
                                    </div>
                                </div>
                            </div>
                        }
                    }
                />
            </div>
            <Show when=move || rooms.device.offers(Feature::Sending)>
            <div class="rooms-workspace__composer rooms-workspace__composer--thread">
                <form
                    class="rooms-workspace__composer-row"
                    on:submit=move |ev| {
                        ev.prevent_default();
                        on_send.run(());
                    }
                >
                    <input
                        class="rooms-workspace__composer-input"
                        type="text"
                        aria-label="Thread reply"
                        placeholder=move || {
                            if matches!(
                                rooms.access.get().map(|access| access.state),
                                Some(RoomAccessState::Live)
                            ) {
                                "Federated thread replies unavailable"
                            } else {
                                "Reply in thread…"
                            }
                        }
                        node_ref=mention.input_ref
                        role="combobox"
                        aria-autocomplete="list"
                        aria-controls="rooms-mention-listbox-thread"
                        aria-expanded=move || (!mention.items.get().is_empty()).to_string()
                        aria-activedescendant=move || {
                            mention.active_descendant("rooms-mention-thread-opt-")
                        }
                        prop:value=move || thread_composer.get()
                        on:input=move |ev| mention.on_input(thread_composer, &ev)
                        on:keydown=move |ev| mention.on_keydown(rooms, thread_composer, &ev)
                        on:blur=move |_| mention.ctx.set(None)
                        disabled=move || !access_allows_thread_writes(rooms.access.get().as_ref())
                    />
                    {mention.popup(
                        rooms,
                        thread_composer,
                        "rooms-mention-listbox-thread",
                        "rooms-mention-thread-opt-",
                    )}
                    <button
                        class="rooms-workspace__composer-send"
                        type="submit"
                        disabled=move || {
                            thread_send_in_flight.get()
                                || thread_composer.get().trim().is_empty()
                                || !access_allows_thread_writes(rooms.access.get().as_ref())
                        }
                    >
                        {move || if thread_send_in_flight.get() { "Sending…" } else { "Reply" }}
                    </button>
                </form>
            </div>
            </Show>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::test_msg;
    use super::*;

    #[test]
    fn transcript_empty_waits_for_the_tail_and_for_older_rows() {
        let none = OlderRows::None;
        assert!(!show_transcript_empty(false, true, none));
        assert!(show_transcript_empty(true, true, none));
        assert!(!show_transcript_empty(true, false, none));
        assert!(!show_transcript_empty(true, true, OlderRows::Unread));
    }

    #[test]
    fn thread_open_helper_is_exact() {
        assert!(is_thread_open(Some(7), 7));
        assert!(!is_thread_open(Some(8), 7));
        assert!(!is_thread_open(None, 7));
    }

    #[test]
    fn the_timeline_holds_top_level_rows_and_counts_their_replies() {
        let mut audit = test_msg(5, "auto-convene: helper (on_mention)", None);
        audit.kind = RoomMessageKind::System;
        let mut transcript = vec![
            test_msg(1, "root 1", None),
            test_msg(2, "reply to 1", Some(1)),
            test_msg(3, "root 3", None),
            test_msg(4, "reply to 3", Some(3)),
            audit,
        ];
        let roots = timeline_roots(&transcript);
        assert_eq!(roots.iter().map(|m| m.seq).collect::<Vec<_>>(), [1, 3]);
        assert_eq!(reply_counts(&transcript), HashMap::from([(1, 1), (3, 1)]));

        // A reply changes a count and no timeline row, so no row is rebuilt.
        transcript.push(test_msg(6, "another reply to 1", Some(1)));
        assert_eq!(timeline_roots(&transcript), roots);
        assert_eq!(reply_counts(&transcript), HashMap::from([(1, 2), (3, 1)]));
    }

    #[test]
    fn should_show_thread_button_only_for_top_level_messages() {
        let root = test_msg(1, "root", None);
        let reply = test_msg(2, "reply", Some(1));
        assert!(should_show_thread_button(&root));
        assert!(!should_show_thread_button(&reply));

        let mut entry = test_msg(3, "not a message", None);
        for kind in [
            RoomMessageKind::ParticipantJoined,
            RoomMessageKind::ParticipantLeft,
            RoomMessageKind::System,
        ] {
            entry.kind = kind;
            assert!(!should_show_thread_button(&entry), "kind: {:?}", entry.kind);
        }
    }
}
